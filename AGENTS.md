# Repository Guidelines

Guidance for AI coding assistants working on this repository. The browser is a from-scratch Rust desktop web browser; design docs under `docs/` are written in Japanese and are normative. Add or update an ADR in `docs/adr/` for architecture or dependency decisions.

## Project Overview

- Single binary: `browser`, built from `crates/browser-app`.
- Multi-threaded, CPU-rendered desktop browser: `winit` + `softbuffer` + `tiny-skia`.
- Per-tab isolation is designed to allow future multi-process tabs.
- Linux and macOS are Tier 1. Wayland is preferred with X11 fallback; macOS requires AppKit work on the main thread.
- The engine is built from scratch; see the forbidden-crate policy below.

## Architecture & Data Flow

### Crate DAG (never reverse)

- `browser-common` — shared IDs, geometry, input, errors, IPC, session, security, memory; no workspace dependencies.
- Foundational crates:
  - `browser-platform` — all OS-specific `cfg(target_os)` code (minor Unix DB-permission exception).
  - `browser-dom` — arena DOM (`Vec<Node>` + `NodeId(u32)`), `Atom(u32)`, dirty `generation()`.
  - `browser-html` — tokenizer and tree builder.
  - `browser-css` — parser, selectors, cascade.
  - `browser-blocker` — content-blocking rules and engine.
  - `browser-storage` — SQLite and config.
- `browser-net` → common, platform, blocker, storage.
- `browser-gfx` → common, platform; `DisplayList`, rasterizer, text, image cache, `CanvasBackend`.
- `browser-layout` → common, dom, css, gfx.
- `browser-js` → common, dom; `JsEngine`, `NoopJsEngine`, optional QuickJS.
- `browser-engine` → per-tab orchestrator: `PageEngine`, `TabWorker`.
- `browser-ui` → winit-independent chrome UI.
- `browser-app` → binary, window loop, CLI.

### Runtime flow

1. The winit app thread handles input and chrome (`BrowserUi` → `UiAction`), and sends active-tab commands through `UiToEngine` mpsc.
2. Each tab runs on an OS thread named `tab-engine-{id}` owning a `PageEngine`; `recv_timeout` waits until the next 50 ms tick deadline and workers wake the winit loop via `WakeCallback` (`AppEvent::Wake`).
3. `PageEngine` loads through `browser-net`: blocker before I/O → cache/cookies/HTTPS-first → `hyper`/`rustls` → decompress.
4. Pipeline: HTML parse → CSS cascade (including `@font-face` collection/fetch/registration; cached `StyleIndex` with full recompute per style pass) → layout → display list → rasterize. Inline `<svg>` is a replaced leaf decoded by resvg.
5. Worker emits `EngineToUi::FrameReady`; the app composites the page + cached disjoint chrome overlay regions directly into softbuffer's `u32` buffer (`compose_into_u32`, with `compose_into_u32_opaque_page` branch-free fast path) and presents. Frames from old geometry are rejected (`page_frame_matches_geometry`) rather than clipped or presented; during a resize burst the page area can be temporarily blank until the coalesced relayout/raster frame arrives (an old `last_frame` may be retained internally, but it is not presented for mismatched geometry).
6. Scrolling uses a content-anchored physical tile cache (`ScrollTileCache`: 256×128 tiles, adaptive 64–256 MiB LRU budget = max visible tile grid + 2 spare rows, clamped; `ScrollTileStats` telemetry). Missing tiles render as contiguous rectangles/strips (`render_static_region_pixels` with `RenderPass::StaticOnly`) and slice; fractional scroll snaps to physical pixels; full paints seed static tiles. Sticky/fixed content is a display-list overlay (`PushSticky`/`PushFixed`), excluded from static tiles and composited from a cached overlay layer (`render_overlay_layer`/`composite_overlay_layer`, exact direct fallback); hit testing and anchor scroll offsets account for it. Wheel bursts coalesce in the app (`ScrollAccumulator`) and worker (`merge_queued_scrolls`).
7. Resize, pointer-move, and hover bursts coalesce (`pending_resize`/`flush_pending_resize`, worker `merge_queued_resizes`/`merge_queued_pointer_moves`); hidden tabs defer layout/raster until visible; hover changes apply on tick and skip layout/paint when computed styles are unchanged. Styling uses cached `StyleIndex` + full recompute (no dirty-subtree hover incremental styling); resize still performs full layout/raster (old `last_frame` is retained internally but not presented for mismatched geometry; the page area can be temporarily blank until the coalesced resize frame arrives); GUI workers set `set_retain_last_frame(false)`.
8. Headless CLI modes bypass windowing entirely; headless pages run a 2s virtual settle before capture.

### Tab lifecycle

- States: `Active` → `BackgroundWarm` (10s) → `Suspended` (300s or 256MB soft-limit LRU).
- Pinned tabs are excluded. Suspension snapshots the page, then drops the engine.
- Only the active tab loads at startup.
- Session persist and undo-close request a live `CaptureSnapshot` with a bounded timeout (scroll, history, form drafts, zoom), falling back to the last cached or minimal snapshot.
- `Stop` cancels the active navigation's shared `CancellationToken` immediately and keeps the previous page; error pages are recorded as history entries and `LoadFailed` carries the resulting `SecurityState`.

### Architectural invariants

- Never reverse the crate DAG. Pure crates (`dom`, `html`, `css`, `layout`, `blocker`) remain OS/network/windowing-free.
- `browser-ui` stays winit-independent; `browser-common` stays engine/OS-free.
- DOM must not parse inline CSS (avoids a `dom` ↔ `css` cycle).
- IPC enums are plain serde data carrying `TabId` to preserve process-boundary decoupling.
- Layout geometry is unzoomed CSS px; viewport is logical post-zoom px; pointer IPC is logical viewport px; `RenderedFrame` is physical px straight RGBA8.
- `transform`/`transform-origin` and individual `translate`/`rotate`/`scale` are visual-only (`PushTransform` in paint + inverse in hit testing); never mutate layout rects. Hit testing applies sticky/fixed translations, transforms, and clip escape for absolute/fixed descendants (e.g. hover submenus escaping header `overflow`).
- Sticky/fixed content must never be baked into content-anchored scroll tiles: static tiles use `RenderPass::StaticOnly`; overlay bounds/signature changes invalidate the cached overlay layer. Anchor scrolling subtracts `sticky_top_extent()`.
- Scroll tile budget is adaptive `clamp(64 MiB, 256 MiB, max visible grid + 2 spare rows)`; fractional scroll snaps to physical pixels; full paints seed static tiles; GUI workers disable `last_frame` retention, and retained/stale frames are never presented for mismatched geometry.
- Web fonts: WOFF1 + WOFF2 (`wuff 0.2.10`, exact-pinned, pure Rust) + raw TTF/OTF, plus `local()` aliases resolved by `TextEngine::register_local_font`. Fetch via `NetClient` (CSP/blocker/cancel/HTTP cache), decode with `browser-gfx::{decode_woff1, decode_woff2}`, register with `TextEngine::register_web_font`, and track per-stylesheet base URLs (external/`@import`/`<style>`). WOFF2 validates signature/size/table count/`totalSfntSize` before calling `wuff`; `memory.web_font_cache_mb` defaults 8 MiB. `local()` does not match full names (ID4) and weight/style descriptors are not applied. See ADR-0005.
- CSS parser must recover from malformed top-level declarations without dropping later rules (FontAwesome fixture parses 710 rules). Logical margin/padding properties map to physical left/right/top/bottom for horizontal-tb LTR.
- CSS features include media-query range syntax, `min/max/clamp/env`, modern viewport/line/container units, `inset`, `aspect-ratio`, `text-indent`, empty pseudo-elements (`content:""` still generates a box), `@property` initial/inherits, `:has()`, `@container` size queries + container units, `color-mix()` srgb/srgb-linear, `flex-flow`, `grid-template`, numeric/negative/span grid placement, `box-shadow` (approximate blur/rounded inset), `outline`, `object-fit` (no `object-position`), and `text-overflow: ellipsis`. Custom properties use persistent chained `Arc<CustomProps>` storage (no per-element full map clone); rule bucketing includes attribute/`:root`/`:is`/`:where` keys with candidate dedup and per-pass media precompute.
- Inline `<svg>` is a replaced layout leaf decoded via resvg (`svg` feature with `text` + `system-fonts`); `<text>` uses system fonts and root `currentColor` is resolved, but external document CSS and registered web fonts are not passed to resvg. Background painting supports linear/radial/repeating gradients and URL images with repeat/size/position; layered backgrounds currently share one repeat/size/position and do not support per-layer longhands or `background-clip`/`background-origin`.
- `<button>` stays a form control (`FormControlState`) while laying out/painting its DOM children and pseudo-elements; do not duplicate a native label.
- Layout invariants: inline positioned containing blocks use inline fragment rects; `content_size` is clip-aware; flex items apply automatic min-content minimums where appropriate; mixed inline/block children are wrapped after blockification; block children inside inline wrappers lay out at containing-block width; grid auto tracks use min-content bases, max-content limits, and auto stretch; empty `content:""` pseudo boxes are generated; transparent buttons must not get a paint fallback fill; text boxes do not inherit positioning/out-of-flow from parents.
- Hidden tabs keep DOM/JS current on tick but defer style/layout/raster; resize frames omit expensive memory reports; stale frames are rejected by geometry; hover coalesces into tick and skips layout/paint when computed styles are unchanged.
- Per-tab `catch_unwind` requires `panic = "unwind"`; do not change it.
- JS calls are synchronous; `DomHostBridge` is not re-entrant; JS navigation/history/title changes are queued as `NavRequest` and applied after dispatch. Classic scripts run before initial layout; initial `defer`/`type=module` run after initial layout; `DOMContentLoaded`/`load`/`readyState` are implemented; dynamic `<script>`/`<img>` are supported. ES modules support import maps (exact/prefix + scopes); `fetch`/XHR/module requests share the `browser-net` CORS implementation and the unified `CookieJar`; CORS responses currently bypass the shared HTTP cache. Watchdog uses base + proportional source budget (1 ms per 512 bytes, max 8s); 3 timeouts/load or OOM disable JS for that load.
- JS Web APIs include `Event`/`CustomEvent`/`MouseEvent`/`KeyboardEvent`/`ErrorEvent`/`PromiseRejectionEvent` (with null/object error diagnostics and `window.reportError`), `HTML*Element`/`SVGElement`/`Attr`/`ShadowRoot`/`Path2D`/`CSSStyleSheet` constructors, `performance` timing/mark/measure, `URL`/`URLSearchParams`, `TextEncoder`/`TextDecoder`, `Blob`/`FormData`/`Headers`/`Request`/`Response`/`AbortController`, `crypto.getRandomValues`/`randomUUID`, `matchMedia`, `requestIdleCallback`, `XMLHttpRequest`, binary `fetch`, `MessageChannel`, `DOMRect`/`getBoundingClientRect`/`getClientRects`, geometry/scroll APIs, expanded `getComputedStyle` incl. `::before`/`::after`, `Range`/`Selection` linked to engine text selection/copy, `MutationObserver`/`ResizeObserver` (box options)/`IntersectionObserver` (`rootMargin` px/%/negative, root scrollport), `createNodeIterator`/`NodeFilter`, `structuredClone`, `CharacterData`/`Text`/`Comment`/`CDATASection`/`ProcessingInstruction` globals/prototypes with CharacterData data methods and `Text.wholeText`/`splitText`, `MutationObserver` `characterData`/`oldValue`, snapshot `NodeList`/`HTMLCollection` (`instanceof`/`item`/`namedItem`/`forEach`/iterator; not live; parser currently creates only Text/Comment nodes), `CSS.escape`/`CSS.supports`, `document.styleSheets`/`CSSStyleSheet`/`adoptedStyleSheets`, `document.cookie` backed by `NetClient`'s shared jar (HttpOnly excluded, non-session persisted, session memory-only), `history.state`/`popstate`, `location.replace`/`reload`, `window.open` (new-tab request), `HTMLDialogElement` (simplified UA top-layer), form validation subset, Canvas 2D composited into layout/paint (`toDataURL`/`toBlob`/`Path2D`/`getTransform`/`reset`/`createPattern`; minimal bitmap text; no WebGL), and `console.error` formatting.
- Web platform subset (ADR-0006): Arena DOM owns `DocumentFragment`/`template.content`, `ShadowRoot`/flat-tree helpers (`shadow_root`, `assigned_nodes`, `assigned_slot`, `shadow_roots`), declarative Shadow DOM (`<template shadowrootmode>` finalized inside-out by the HTML tree builder), composed-path retargeting, and closed-root hiding. CSS scoping lives in `browser-css` (`:host`/`:host(...)`/`::slotted(...)`, shadow `<style>` via `build_shadow_stylesheets`); document rules must not leak into shadow trees, and inheritance crosses host/slot boundaries. `DomHostBridge` defaults/native methods cover Shadow DOM, `set_adopted_style_sheets`, `commit_canvas`/`encode_png`, `selection_text`/`clear_selection`, `history_state`, `form_submit`/`form_reset`, and `css_supports`; keep them synchronous and non-reentrant. Selection is engine-owned (`TextSelection`/`TextPosition`, highlight in display list, `EngineToUi::CopyText` to system clipboard, JS `getSelection()` linkage); form validation is a JS subset (required/email/url/pattern/number range/customError).
- JS/CSS out of scope for v1 or deferred: CSS keyframes/animation timeline/Web Animations API, iframe browsing contexts, contenteditable/popover, manual slot assignment/`slot.assign`/real `delegatesFocus`/`:host-context`/`::part`/`exportparts`/shadow `<link>`/`@import`/`clonable`/`serializable`/`getHTML`, full form constraint validation (step/tooLong/tooShort/badInput/radio lists/FACE), WebAssembly/WebGL/WebGPU/WebRTC/media-MSE/Service Worker/IndexedDB/Web Push/`crypto.subtle`, extensions/devtools, and full WPT conformance. GitHub repo SSR is good; JS-enabled hydration is still blocked by the 32MB default heap and React commit recursion/timeout (`reportError`/`customElements`/Shadow DOM blockers cleared); blood-lang Canvas 2D composites but heavy effects hit the watchdog (3 timeouts disable JS for the load); YouTube default is a static skeleton, JS-enabled stops on unimplemented APIs and video is out of scope.
- Pinned tabs form a prefix of the tab strip: pinning inserts after existing pinned tabs, unpinning moves to the start of the unpinned suffix, and drag reorder (`MoveTabTo`) stays within the pinned or unpinned section.
- The web→`file:`/`about:` guard covers direct links, Ctrl/middle-click new tabs, and JS navigations; `history.pushState`/`replaceState` require the same origin. `site_key()` returns `file://` for local pages so per-site JS settings/toggles work; the default `allowlist` blocks local site JS until enabled per-site.
- `<input type="file">` stores the picked path in `FormControlState::Text { input_type: "file" }`; it emits `OpenFileDialog`, receives `FileInputResult`, and submits a multipart file part.
- New IPC: `OpenFileDialog`, `FileInputResult`, `CaptureSnapshot`, `StartDownload.tab_id`, `LoadFailed.security`, `LoadFinished.same_document`, `CopyText`.

## Key Directories

| Path | Purpose |
|---|---|
| `crates/browser-common/` | Shared types, IPC, errors, session, geometry, security, memory |
| `crates/browser-platform/` | OS-specific platform integration behind `cfg(target_os)` |
| `crates/browser-dom/` | Arena DOM, shadow roots/flat-tree/slot helpers, template content, dirty-generation tracking |
| `crates/browser-html/` | HTML tokenizer/tree builder (incl. declarative Shadow DOM) and minimal XML parser (`xml.rs`) |
| `crates/browser-css/` | CSS parser, selectors/cascade, Shadow DOM scoping (`:host`/`::slotted`) |
| `crates/browser-blocker/` | Content blocking and built-in rules |
| `crates/browser-storage/` | SQLite persistence and configuration |
| `crates/browser-net/` | HTTP/TLS, cache, CORS (`cors.rs`), shared cookies, CSP, downloads |
| `crates/browser-gfx/` | Display lists, rasterization, text, image cache, canvas backend, PNG encode (`encode_rgba_png`), WOFF1/WOFF2 decode (`webfont.rs`) |
| `crates/browser-layout/` | Box tree, layout (flex/grid/sticky/fixed), paint, hit testing |
| `crates/browser-js/` | JS engine abstraction, `bootstrap.js` Web platform subset, optional QuickJS bridge |
| `crates/browser-engine/` | Per-tab `PageEngine`, `TabWorker`, selection/copy, forms validation glue, headless helpers, web fonts, fixtures |
| `crates/browser-ui/` | Winit-independent browser chrome UI |
| `crates/browser-app/` | Binary entry point, window loop, tabs, composition, CLI |
| `docs/` | Japanese normative specs `01`–`09` and `adr/` decision records (incl. ADR-0005 web fonts, ADR-0006 Web platform subset) |
| `scripts/bench.sh` | Local benchmark and binary-size script |
| `.github/workflows/ci.yml` | CI formatting, clippy, tests, release builds |

Embedded assets loaded via `include_str!`: `crates/browser-blocker/assets/builtin_rules.txt`, `crates/browser-css/assets/ua.css`, and `crates/browser-js/src/bootstrap.js`. Engine test fixtures live under `crates/browser-engine/tests/fixtures/`.

## Development Commands

```bash
# Environment
direnv allow                    # or: nix develop

# Build and run
cargo check --workspace
cargo build -p browser-app      # binary at target/debug/browser
cargo build --release -p browser-app
cargo run -p browser-app -- https://example.com

# Headless modes (no display required)
cargo run -p browser-app -- --headless-render out.png --window-size 1024x768 file.html
cargo run -p browser-app -- --dump-dom URL
cargo run -p browser-app -- --dump-layout URL
cargo run -p browser-app -- --zoom <f>

# Format, lint, test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test -p browser-layout
cargo test -p browser-engine --test engine_tests <name>
cargo test -p browser-engine --test rendering_tests --test sticky_tests
cargo test -p browser-engine --test webfont_tests --test scroll_perf_tests
cargo test -p browser-engine --features js-engine --test js_tests
cargo test --workspace --no-default-features
cargo doc --workspace --no-deps --open

# Benchmarks
scripts/bench.sh                # BENCH_FIXTURE=<path> selects fixture
```

- `cargo nextest` is available in the Nix devShell, but CI uses `cargo test`.
- Nix provides only a devShell (no package outputs).
- GUI runs need Wayland/X11 or `xvfb`; headless modes need no display.

## Code Conventions & Common Patterns

- **Edition/toolchain:** Rust edition 2024, `rust-version = "1.85"`, resolver 2.
- **Errors:** `thiserror` per-crate error enums with `From` conversions; `anyhow` only in `browser-app`.
- **Panics:** no `.unwrap()`, `.expect()`, or `panic!` in production code. Workspace clippy warns, and CI `-D warnings` makes them fatal. Tests opt in with `#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`.
- **Unsafe:** `#![forbid(unsafe_code)]` on library crates except `browser-js` (one scoped transmute in `quickjs.rs` under `js-engine`); `browser-app` uses `#![deny(unsafe_code)]` with the mimalloc constructor exception.
- **Threading:** never block the winit main thread on heavy parsing or synchronous I/O. Per-tab workers use std `mpsc` with a 50ms tick deadline (`recv_timeout`) and wake the event loop on events; `Stop` cancels the shared cancellation handle. `PageEngine` is intentionally `!Send` (QuickJS). `NetClient` owns a 2-worker Tokio runtime named `browser-net`. `Storage` is `Send` but not `Sync`; share as `Arc<Mutex<Storage>>` with poison recovery.
- **Traits/DI:** `JsEngine`, `DomHostBridge`, `ContentBlocker`, `ImageResolver`, `CanvasBackend`, `MemoryUsage`. Inject via constructors/builders such as `EngineConfig::with_*` and `NetClient::with_blocker`.
- **Data representation:** arena DOM and `Arc<ComputedStyle>`; inherited custom properties use persistent chained `Arc<CustomProps>`; file input values live in `FormControlState::Text` with `input_type = "file"`; serde only at IPC/session/config/cache/display-list boundaries. Hot paths use `rustc_hash`, `smallvec`, `bitflags`.
- **Observability:** `tracing` with `RUST_LOG` (default `warn`).
- **Defensive limits:** HTML 32MB; DOM depth 512 / 500k nodes; CSS 10MB; image 64MB / 16384px; frame/window 16_384px (`MAX_FRAME_DIMENSION` aligned with compose's `MAX_WINDOW_DIMENSION`, 64 MiPixel cap); canvas commit 64MiB / 16384px (base64 bridge, same for `toDataURL`/`toBlob`); CORS preflight cache 256 entries / `Access-Control-Max-Age` ≤ 7,200s; scroll tile cache adaptive 64–256 MiB (max visible grid + 2 spare rows); web font cache 8 MiB (WOFF2 header `totalSfntSize` precheck before decode); glyph cache 8 MiB; shaping cache 4096 entries / 4 MiB; scaled image cache half the image budget; gzip 64MB; 10 redirects; JS watchdog base + proportional source budget (3 timeouts/load or OOM disables JS). Preserve defensive clamping and caps.
- **Security:** blocker runs before requests; host allowlist overrides; web pages cannot navigate to `file:`/`about:` (including Ctrl/middle-click new tabs and JS navigation); `pushState`/`replaceState` are same-origin; enforce CSP; never disable TLS verification; use SQL bound parameters; exclude password drafts from session snapshots; create DB with `0600`; SQLite uses WAL, `foreign_keys`, and `PRAGMA user_version`. CORS for `fetch`/XHR/modules is centralized in `browser-net` (`CorsRequest`/`CorsMode`/`CredentialsMode`, preflight cache bounded, credentials/redirect/opaque no-cors; CORS responses bypass the shared HTTP cache). `document.cookie` shares `NetClient`'s single `CookieJar` with the network: HttpOnly is invisible/unsettable from script, non-session cookies persist to SQLite, session cookies stay in memory, `SameSite=None` requires `Secure`, and the public-suffix list is small. Inline SVG resvg decoding disables external document CSS/web fonts and external href resolution.
- **Window/resize:** Wayland maximized/fullscreen configures reporting 0x0 or stale sizes fall back to monitor size minus decorations; `ScaleFactorChanged` preserves logical size until the following `Resized`; resize coalesces in app/worker, stale frames are rejected by geometry, hidden tabs defer layout/raster, and crash recovery keeps the latest viewport/scale; physical sizes use `round`. WSLg X11 4K scale trap workaround is `WINIT_X11_SCALE_FACTOR=1`.
- **Modules/docs:** private submodules with curated `pub use`; public items carry rustdoc referencing `docs/NN §...`.
- **Platform/identifiers:** keep `cfg(target_os)` in `browser-platform` (minor Unix DB-permission exception); centralize identifiers in `browser_common::app_info`.
- **Forbidden crates (full-scratch policy):** `html5ever`, `markup5ever`, `kuchiki`, `cssparser`, `selectors`, `lightningcss`, `taffy`, `stylo`, `servo`, `wry`, `webkit2gtk`, `v8`, `rusty_v8`, `mozjs`, `openssl-sys`, `gtk4`, `qt`, `skia-safe`, `cef`. Never commit EasyList/EasyPrivacy lists.

## Important Files

- Workspace/build: `Cargo.toml`, `Cargo.lock`, `flake.nix`, `.github/workflows/ci.yml`, `scripts/bench.sh`.
- Shared/app: `crates/browser-common/src/{ipc,error,session,ids,security,geometry,memory,url}.rs`; `crates/browser-app/src/{main,app,tabs,session,compose,cli}.rs`.
- Engine/UI: `crates/browser-engine/src/{lib,page,worker,load,interact,js_host,config,headless,snapshot,forms}.rs`; `crates/browser-ui/src/{ui,state,render}.rs`; engine tests `crates/browser-engine/tests/{rendering_tests,sticky_tests,webfont_tests,scroll_perf_tests}.rs`.
- DOM/HTML/CSS/layout/gfx: `crates/browser-dom/src/{tree,serialize}.rs`; `crates/browser-html/src/{lib,treebuilder,xml}.rs`; `crates/browser-css/src/{parser,style,selector,properties}.rs`; `crates/browser-layout/src/{lib,boxtree,paint,flex,grid,inspect,util}.rs`; `crates/browser-gfx/src/{display_list,raster,text,image,webfont}.rs`.
- Network/blocker/JS/storage/platform: `crates/browser-net/src/{client,request,cors,cookies,transport,cache,csp,download,error}.rs`; `crates/browser-blocker/src/lib.rs`; `crates/browser-js/src/{engine,bridge,quickjs,bootstrap.js,types}.rs`; `crates/browser-engine/src/{interact,js_host,load,page,forms,snapshot}.rs`; `crates/browser-storage/src/{db,config}.rs`; `crates/browser-platform/src/lib.rs`.
- Normative docs: `docs/02-architecture.md`, `docs/08-platform-and-build.md`, `docs/09-roadmap-and-testing.md`, plus all `docs/01`–`09` and `docs/adr/` (including `docs/adr/0005-web-fonts.md`, `docs/adr/0006-web-platform-dom-shadow-cors.md`). Fixtures: `crates/browser-css/tests/fixtures/font-awesome-min.css`, `crates/browser-engine/tests/fixtures/Inter-Regular.woff`.

## Runtime/Tooling Preferences

- Cargo workspace with 14 members; `Cargo.lock` v4 is committed. Workspace dependencies are exact-pinned (`=x.y.z`). No `.cargo/config.toml`, vendoring, or `build.rs`.
- Feature chain: `browser-app` default `js-engine` → `browser-engine/js-engine` → `browser-js/js-engine` (`rquickjs`, QuickJS-ng). `browser-engine` and `browser-js` have default features off. `browser-gfx` default `svg` enables `resvg` with `text` + `system-fonts` (binary size impact); WOFF2 decoding uses exact-pinned `wuff 0.2.10` (pure Rust, ADR-0005).
- `--no-default-features` on `browser-app` disables JS only; `browser-gfx` SVG and WOFF2 decoding stay enabled through dependency defaults.
- Release profile: `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "unwind"` (required for per-tab isolation). Current release binary is roughly 15.4 MB (target < 15 MB is slightly exceeded).
- Nix flake uses flakelight + rust-overlay: stable Rust (rust-src/clippy/rustfmt), pkg-config, cargo-nextest, sqlite, nodejs; Linux adds wayland, libxkbcommon, libx11, libxcursor, libxi, libxrandr, fontconfig, freetype and `LD_LIBRARY_PATH` setup.
- Native C compiler required for bundled `rusqlite`, optional `rquickjs`, and `mimalloc`. TLS is pure Rust `rustls` + `ring`; no OpenSSL.
- Runtime environment uses standard XDG variables/`HOME` and `COLORSCHEME`/`GTK_THEME`; there are no custom `BROWSER_*` variables.
- `Cargo.toml` is authoritative over stale prose in `docs/08-platform-and-build.md` (e.g. release profile, `js-engine` defaults).

## Testing & QA

- Standard `cargo test` only; no `insta`, `proptest`, `tempfile`, or `criterion`.
- Unit tests live inline under `#[cfg(test)]` or in `src/tests.rs`. Integration tests live in `crates/*/tests/*.rs`: CSS cascade/selectors (incl. `font-awesome-min.css` recovery), layout (flex/grid/button/transform), graphics, UI `chrome_ui`, and engine `engine_tests`, `corpus_tests`, `robustness_tests`, `scroll_perf_tests`, `rendering_tests`, `sticky_tests`, `webfont_tests`, `headless_input_tests`, `js_tests`, with helpers in `tests/support/mod.rs` and fixtures/corpus in `tests/fixtures/` (including `fragments.html` and `Inter-Regular.woff`).
- Focused tests cover scroll tile cache parity/adaptive 4K budget/strip rendering, sticky/fixed overlay parity/hit testing/anchor offsets, Back/Forward anchor scroll restore, web font WOFF1/WOFF2 fallback/registration/budget, direct `u32` composition and opaque fast path, hidden-tab deferral, hover coalescing/submenu clip escape, resize coalescing/stale frames, Wayland maximized resize fallback, live session/undo snapshots, crash recovery viewport/scale, file upload/multipart, pinned ordering, error-page history, JS keyup/innerText/cloneNode/scoped selectors/navigation guards/modules/observers/canvas/CORS, and UI blur/drag/paste. Web-platform tests cover customElements/Shadow DOM/slots/declarative Shadow DOM/CSS scoping, CORS fetch/XHR/module + preflight/credentials/redirects, shared cookies/HttpOnly/SameSite, importmap scopes, constructable stylesheets/adoptedStyleSheets, reportError diagnostics, selection/copy/clipboard IPC, form validation subset/dialog, observer options/rootMargin, Canvas 2D compositing/toDataURL, and structuredClone/CSS.escape/supports.
- No golden/snapshot expected files, reftest harness, runnable doctests, coverage thresholds, or ignored tests.
- Network tests use local loopback servers (`browser-net/src/tests.rs`, engine support `TestServer`). Use a manual Tokio runtime + `block_on`; do not use `#[tokio::test]`. Use local `TempDir` helpers under `std::env::temp_dir()` instead of `tempfile`.
- `browser-net` tests use real sleeps and are slower/timing-sensitive; worker tests wait up to 10–20s.
- `crates/browser-engine/tests/js_tests.rs` is gated with `#![cfg(feature = "js-engine")]`; run with `--features js-engine` or `--all-features`. Web font tests use `fixtures/Inter-Regular.woff` and `crates/browser-gfx/tests/fixtures/Abel.google.woff2` (OFL 1.1). Run `cargo test -p browser-net` for CORS/cookie persistence tests.
- CI (`.github/workflows/ci.yml`, Ubuntu + macOS on pushes to `main` and PRs): `cargo fmt --all -- --check`; clippy with `-D warnings`; `cargo test --workspace --all-features`; release builds with default and `--no-default-features`; Linux reports `ls -l target/release/browser` size only.
- No Windows CI, GUI/Xvfb test job, or benchmark job. All tests must run headless without external network access.
- `scripts/bench.sh` runs blocker bench + headless render timing + binary size + optional GUI RSS hint. `crates/browser-blocker/examples/bench.rs` is the manual release benchmark.
