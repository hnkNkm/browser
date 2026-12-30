# Repository Guidelines

Guidance for AI coding assistants working in this repository. `browser` is a from-scratch Rust desktop web browser. Design docs under `docs/` are written in Japanese and are normative; add or update an ADR in `docs/adr/` for architecture or dependency decisions. Source and `Cargo.toml` are authoritative when docs drift.

## Project Overview

- Single binary: `browser`, built from `crates/browser-app`.
- Multi-threaded, CPU-rendered desktop browser: `winit` + `softbuffer` + `tiny-skia`.
- Per-tab isolation: one OS thread per tab (`TabWorker` owning a `!Send` `PageEngine`), structured for future multi-process tabs.
- Tier 1 platforms: Linux (Wayland preferred, X11 fallback) and macOS (AppKit work on main thread). Windows is Tier 2/future.
- The engine is built from scratch: custom HTML parser, arena DOM, CSS cascade/layout, display list/rasterizer, network stack, and optional QuickJS JS engine.
- Rust edition 2024, `rust-version = "1.92"`, version `0.1.0`, dual license `MIT OR Apache-2.0`.
- JS is optional via `rquickjs` behind the `js-engine` feature; `--no-default-features` builds without JS.

**Forbidden crates (full-scratch policy):** never add `html5ever`, `markup5ever`, `kuchiki`, `cssparser`, `selectors`, `lightningcss`, `taffy`, `stylo`, `servo`, `wry`, `webkit2gtk`, `v8`, `rusty_v8`, `mozjs`, `openssl-sys`, `gtk4`, `qt`, `skia-safe`, `cef`. Never commit EasyList/EasyPrivacy lists.

## Architecture & Data Flow

### Crate DAG (never reverse)

- `browser-common` — shared IDs, geometry, color, input, errors, IPC, session, security, memory, url; no workspace dependencies.
- `browser-platform` → common — all OS-specific `cfg(target_os)` code (dirs, clipboard, file dialog, memory, open, theme).
- `browser-dom` → common — arena DOM (`Vec<Node>`, `NodeId(u32)`, `Atom(u32)`), shadow roots/flat-tree/slot helpers, template content, dirty generation.
- `browser-html` → common, dom — tokenizer/tree builder (incl. declarative Shadow DOM) and minimal XML parser (`xml.rs`).
- `browser-css` → common, dom — parser, selectors/cascade, Shadow DOM scoping (`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)`), `StyleIndex`, `StyleTree`.
- `browser-blocker` → common — content-blocking rules/engine and built-in rules.
- `browser-storage` → common, platform — SQLite persistence and config.
- `browser-net` → common, platform, blocker, storage — HTTP/TLS, cache, cookies, CORS, CSP, XFO, downloads.
- `browser-gfx` → common — display list, rasterizer, text/shaping, image cache/decode, canvas backend, PNG encode, WOFF1/WOFF2 decode (no windowing/network/platform deps).
- `browser-layout` → common, dom, css, gfx — box tree, layout (flex/grid/sticky/fixed/frameset), paint, hit testing.
- `browser-js` → common, dom — `JsEngine` trait, `NoopJsEngine`, optional `QuickJsEngine` (`rquickjs`, `bootstrap.js`), `DomHostBridge`.
- `browser-engine` → common, html, css, dom, layout, gfx, net, js, storage — per-tab orchestrator: `PageEngine`, `TabWorker`, `FrameTree`, headless, snapshot, forms, interact.
- `browser-ui` → common, gfx, storage, platform — winit-independent chrome UI.
- `browser-app` → all — binary, winit loop, tabs, composition, CLI.

`docs/02-architecture.md` has a stale mermaid DAG (shows `gfx --> platform`; actual `browser-gfx` depends only on `browser-common`) and stale thread-model prose (tab thread pool/storage worker; actual is one OS thread per tab and no storage/decode worker threads). Trust `crates/*/Cargo.toml` and source.

### Runtime flow

1. App thread handles input/chrome (`BrowserUi` → `UiAction`); `TabManager` sends `UiToEngine` over std `mpsc` to per-tab `TabWorker` OS thread (`tab-engine-{id}`). Workers tick every 50 ms (`recv_timeout`), wake the app via `WakeCallback` (`AppEvent::Wake`); `catch_unwind` isolates panics; `Stop` cancels a shared `CancellationToken`.
2. `PageEngine::navigate_internal` (`crates/browser-engine/src/load.rs`): cancel prior token → `web_to_local_blocked` guard → about pages or `NetClient::fetch_blocking` → attachment/download → HTML size cap → CSP header parse → `parse_document_with_options` → base URL/import map/forms → blocker cosmetic CSS + stylesheets + web fonts → JS engine + classic scripts + dynamic images → `rebuild_styles` → images/favicon → `rebuild_layout` → `rebuild_display_list` → JS lifecycle (`InteractiveReady`/`Interactive`/`Complete`) → apply queued `NavRequest`/`ScrollRequest` → frame sync.
3. Network (`browser-net/src/client.rs`): blocker before I/O → cache/cookies → HTTPS-First → hyper/rustls → decompress; `NetClient` owns a 2-worker Tokio runtime named `browser-net`; `fetch_blocking` offloads if already inside a runtime. Defaults: 16 MiB mem cache, 128 MiB disk, 32 MiB response, 64 MiB decompressed, 10 s connect, 30 s request, 10 redirects.
4. Layout/paint: `StyleTree` (`Arc<ComputedStyle>`) → `LayoutTree::layout` → `build_display_list_with_selection` → `Rasterizer::render` → `RenderedFrame` (straight RGBA8, physical px). App composites page + cached disjoint chrome `OverlayRegion`s into softbuffer `u32` via `compose_into_u32_opaque_page`; stale frames are rejected by `page_frame_matches_geometry`.
5. Scrolling: `ScrollTileCache` (256×128 physical tiles; adaptive 64–256 MiB = max visible grid + 2 spare rows). Missing tiles render as strips via `render_static_region_pixels` (`RenderPass::StaticOnly`); fractional scroll snaps to physical px; full paints seed static tiles; `ScrollTileStats` telemetry. Sticky/fixed excluded from tiles (`PushSticky`/`PushFixed`) and composited from a cached overlay layer.
6. Frames/iframes: `FrameTree`/`FrameDocument` in `browser-engine/src/frames.rs`; `FrameId(0)` = root. Child frames share the tab's `NetClient`, `Storage`, `Rasterizer`/caches, web-font budget, image IDs, and parent `ScrollTileCache`; no per-frame threads, runtimes, or tile caches. Child display lists embed via `DisplayItem::DrawFrame` + `PushViewport`/`PopViewport` and rasterize once by the parent.
7. JS: `JsEngine` is intentionally not `Send` (QuickJS single-threaded); `DomHostBridge` is synchronous and non-reentrant. Classic scripts run before initial layout; `defer`/`type=module` after; `DOMContentLoaded`/`load`/`readyState` implemented. Navigation/history/title changes queue as `NavRequest` and apply after dispatch. Watchdog: base + proportional source budget (1 ms/512 B, max 8 s); 3 timeouts/load or OOM disables JS; gaps >1 ms credited as OS scheduling stalls. Child frames run independent QuickJS realms when site JS is allowed and `ALLOW_SCRIPTS` is present (budgets below).
8. Web fonts: WOFF1/WOFF2 (`wuff 0.2.10`, exact-pinned, pure Rust) + raw TTF/OTF + `local()` aliases. Fetch via `NetClient` (CSP/blocker/cancel/HTTP cache), decode via `browser-gfx::{decode_woff1, decode_woff2}`, register via `TextEngine::register_web_font`; per-stylesheet base URLs; `memory.web_font_cache_mb` default 8 MiB; WOFF2 validates signature/size/table count/`totalSfntSize` before decode; `local()` does not match full names (ID4) and weight/style descriptors are not applied. See ADR-0005.
9. Storage/security: SQLite WAL + `foreign_keys` + `PRAGMA user_version`; DB file `0600` on Unix. Blocker runs before requests; host allowlist overrides; web pages cannot navigate to `file:`/`about:` (direct links, Ctrl/middle-click new tabs, JS navigation); `pushState`/`replaceState` require same origin; `site_key()` returns `file://` for local pages (default allowlist blocks local site JS until enabled per-site). CSP (`csp.rs`), XFO (`xfo.rs`), CORS (`cors.rs`), shared `CookieJar` (`cookies.rs`), and `SandboxFlags` (`browser-common/src/security.rs` + `frames.rs`) enforced. Never disable TLS verification.

### Architectural invariants

- Never reverse the crate DAG. Pure crates (`dom`, `html`, `css`, `layout`, `blocker`) remain OS/network/windowing-free; `browser-gfx` has no windowing/network/platform deps; `browser-ui` stays winit-independent; `browser-common` stays engine/OS-free.
- DOM must not parse inline CSS (avoids `dom` ↔ `css` cycle).
- IPC enums (`browser-common/src/ipc.rs`) are plain serde data carrying `TabId`. Current IPC includes `OpenFileDialog`, `FileInputResult`, `CaptureSnapshot`, `StartDownload.tab_id`, `LoadFailed.security`, `LoadFinished.same_document`, `CopyText`.
- Geometry: layout geometry is unzoomed CSS px; viewport is logical post-zoom px; pointer IPC is logical viewport px; `RenderedFrame` is physical px straight RGBA8.
- `transform`/`transform-origin` and individual `translate`/`rotate`/`scale` are visual-only (`PushTransform` + inverse hit testing); never mutate layout rects.
- Sticky/fixed content must never be baked into content-anchored scroll tiles; static tiles use `RenderPass::StaticOnly`; overlay bounds/signature changes invalidate the cached overlay layer.
- Inner scrolling: `overflow: auto/scroll` containers keep per-node offsets in `PageEngine`/`FrameDocument`, clamp to per-container scrollable overflow, translate paint/hit-testing/text geometry, and chain wheel scrolling through nested containers and frames to the page; JS `Element.scrollTop`/`scrollLeft`/`scrollTo`/`scrollBy`/`scroll` are wired to root/child-frame inner offsets (clamped, display-list invalidation, non-bubbling `scroll` events for inner containers coalesced/bounded); page scrolls (wheel/JS/find/history/fragment/snapshot) dispatch document-targeted bubbling `scroll` events reaching `window` (coalesced/bounded); `Element.scrollIntoView()` scrolls enclosing inner containers with `block`/`inline` options, the page, and parent frame containers (local + cross-frame remote proxies; requests apply after the JS callback so same-callback geometry reads are stale); find initial/next/previous auto-scrolls enclosing inner containers (including parent containers around iframes) and dispatches inner-container `scroll` events (root + child); `scrollWidth`/`scrollHeight` return `clientWidth/Height + max_inner_scroll` for overflow containers and max(client, `content_size`) for `documentElement`/`body`; offsets persist in `TabSnapshot.inner_scroll`/`SessionHistoryEntry.inner_scroll`/`FrameHistoryEntry.inner_scroll` (serde default, max 64/doc, stale-node validation/clamping, history + session round-trip) and reset on navigation. Overlay scrollbars (10 CSS px thick, 20 px minimum thumb, proportional thumb) are painted in a dedicated overlay pass (never baked into scroll tiles) for root/child page and inner containers, hidden for `overflow: auto` when content fits and shown for `overflow: scroll`; thumb drag and track click (pages one viewport) update offsets and dispatch `scroll` events. Remaining limits: no CSS scrollbar styling (`scrollbar-color`/`scrollbar-width`/`::-webkit-scrollbar`), no hover/active states/rounded thumbs/arrow buttons, track click pages one viewport instead of jumping the thumb, rotated/skewed containers use axis-aligned approximations, root page scrollbar visibility follows page `max_scroll` (does not consult `html`/`body` `overflow: hidden`); `overflow: hidden/clip` not scrollable; non-scrollable element `scrollWidth`/`scrollHeight` still equals client size; `scrollIntoView` requests apply after the callback.
- Frame child layout uses the frame content rect as viewport with `zoom = 1.0` (parent zoom applied by parent display list); `LayoutTree::frame_local_point`/`frame_content_rect` map root points to child coordinates; frameset `rows`/`cols` track allocation is Chrome-compatible (fixed → percent → star).
- Frame budgets/resources: 16 default/32 hard child frames, depth 8, 8 MiB HTML/frame, 1 MiB `srcdoc`, 16 MiB total child HTML, 100k/frame and 250k total DOM nodes/layout boxes/display items, 8 s eager load deadline, 10 s offscreen display-list trim. `ResourceType::Frame` maps to blocker `TYPE_DOCUMENT`; CSP `frame-src` → `child-src` → `default-src`, `frame-ancestors`, and `X-Frame-Options` (`DENY`/`SAMEORIGIN`; `ALLOW-FROM` ignored) enforced. `SandboxFlags` has 4 flags (`ALLOW_SCRIPTS`, `ALLOW_SAME_ORIGIN`, `ALLOW_FORMS`, `ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION`); without `ALLOW_SAME_ORIGIN` the frame has an opaque origin (cookie/localStorage denied). Frame scroll/navigation/resize calls `invalidate_frame_composition()` (full parent display-list/overlay/tile reset).
- Child JS: independent QuickJS realms only when site JS is allowed, `ALLOW_SCRIPTS` present, and budget remains: default 4 MiB/child (`javascript.frame_max_heap_mb`, clamp 4–8 MiB), max 4 JS frames, 16 MiB child pool (`frame_js_pool_bytes`), root heap reduced to `total - pool` while any child realm is active, tab total `javascript.max_heap_mb` default 32 MiB; 3 timeouts/OOM disables only that child realm. Same-origin `contentWindow`/`contentDocument`/`parent`/`top`/`frames`/`frameElement` + `postMessage` via `JsHost`/`HostWorld`/`frame_op` and `bootstrap.js`; cross-origin DOM access throws `SecurityError` / `contentDocument === null`; remote proxies cover only the required same-origin surface (no arbitrary cross-realm globals/listeners/shared `sessionStorage`); child `<select>` overlays and frame scrollbars are not drawn.
- Tab lifecycle: `Active` → `BackgroundWarm` (10 s) → `Suspended` (300 s or 256 MB soft-limit LRU). Pinned tabs excluded. Suspension snapshots the page then drops the engine. Only the active tab loads at startup. Session persist/undo-close requests a live `CaptureSnapshot` with bounded timeout (scroll, history, form drafts, zoom, child-frame URL/scroll map in `SessionHistoryEntry.frames`/`TabSnapshot.frames`), falling back to cached/minimal snapshot; suspension drops `FrameTree`, child DOM/form drafts are not persisted. `Stop` cancels the active navigation's shared `CancellationToken` immediately and keeps the previous page; error pages are recorded as history entries and `LoadFailed` carries the resulting `SecurityState`.
- Resize/pointer/hover/scroll bursts coalesce (`pending_resize`/`flush_pending_resize`, worker `merge_queued_resizes`/`merge_queued_pointer_moves`/`merge_queued_scrolls`); hover changes apply on tick and skip layout/paint when computed styles are unchanged; hidden tabs keep DOM/JS current on tick but defer layout/raster; GUI workers set `set_retain_last_frame(false)`; frames from old geometry are rejected (`page_frame_matches_geometry`) and never presented (page area may be temporarily blank during a resize burst).
- Pinned tabs form a prefix of the tab strip: pinning inserts after existing pinned tabs, unpinning moves to the start of the unpinned suffix, drag reorder (`MoveTabTo`) stays within the pinned or unpinned section.
- `panic = "unwind"` is required for per-tab `catch_unwind`; do not change it.
- `<button>` stays a form control (`FormControlState`) while laying out/painting its DOM children and pseudo-elements; do not duplicate a native label.
- `<input type="file">` stores the picked path in `FormControlState::Text { input_type: "file" }`; emits `OpenFileDialog`, receives `FileInputResult`, and submits a multipart file part.
- Keep `cfg(target_os)` code in `browser-platform` (minor Unix DB-permission exception in `browser-storage/src/db.rs`); centralize app identifiers in `browser_common::app_info`.
- Preserve defensive clamping and caps (see list below); do not bypass the DAG; add/update an ADR for architecture or dependency changes.

### Web platform subset and deferred features

- Shadow DOM (ADR-0006): Arena DOM owns `DocumentFragment`/`template.content`, `ShadowRoot`/flat-tree helpers (`shadow_root`, `assigned_nodes`, `assigned_slot`, `shadow_roots`), declarative `<template shadowrootmode>` finalized inside-out by the HTML tree builder, composed-path retargeting, closed-root hiding. CSS scoping in `browser-css` (`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)`, shadow `<style>` via `build_shadow_stylesheets`); document rules must not leak into shadow trees; inheritance crosses host/slot boundaries. `DomHostBridge` covers Shadow DOM, `set_adopted_style_sheets`, `commit_canvas`/`encode_png`, `selection_text`/`clear_selection`, `history_state`, `form_submit`/`form_reset`, `css_supports`. Selection is engine-owned (`TextSelection`/`TextPosition`, highlight in display list, `EngineToUi::CopyText` to clipboard, JS `getSelection()` linkage); form validation is a JS subset (required/email/url/pattern/number range/customError).
- JS Web APIs cover events (`Event`/`CustomEvent`/`MouseEvent`/`KeyboardEvent`/`ErrorEvent`/`PromiseRejectionEvent`), constructors (`HTML*Element`/`SVGElement`/`Attr`/`ShadowRoot`/`Path2D`/`CSSStyleSheet`), `performance`, `URL`/`URLSearchParams`, `TextEncoder`/`TextDecoder`, `Blob`/`FormData`/`Headers`/`Request`/`Response`/`AbortController`, `crypto.getRandomValues`/`randomUUID`, `matchMedia`, `requestIdleCallback`, `XMLHttpRequest`, binary `fetch`, `MessageChannel`, DOM geometry/scroll APIs, expanded `getComputedStyle` incl. `::before`/`::after`, `Range`/`Selection` linked to engine selection/copy, `MutationObserver`/`ResizeObserver` (box options)/`IntersectionObserver` (`rootMargin` px/%/negative, root scrollport), `createNodeIterator`/`NodeFilter`, `structuredClone`, `CharacterData`/`Text`/`Comment`/`CDATASection`/`ProcessingInstruction` with `Text.wholeText`/`splitText`, `MutationObserver` `characterData`/`oldValue`, snapshot `NodeList`/`HTMLCollection` (not live; parser currently creates only Text/Comment nodes), `CSS.escape`/`CSS.supports`, `document.styleSheets`/`CSSStyleSheet`/`adoptedStyleSheets`, `document.cookie`, `history.state`/`popstate`, `location.replace`/`reload`, `window.open` (new-tab request), `HTMLDialogElement` (simplified UA top-layer), form validation subset, Canvas 2D composited into layout/paint (`toDataURL`/`toBlob`/`Path2D`/`getTransform`/`reset`/`createPattern`; minimal bitmap text; no WebGL), and `console.error` formatting. See ADR-0006 and `docs/03`/`docs/05`.
- CSS supports media-query range syntax, `min/max/clamp/env`, modern viewport/line/container units, `inset`, `aspect-ratio`, `text-indent`, empty pseudo-elements (`content:""` still generates a box), `@property` initial/inherits, `:has()`, `@container` size queries + container units, `color-mix()` srgb/srgb-linear, `flex-flow`, `grid-template`, numeric/negative/span grid placement, `box-shadow` (approximate blur/rounded inset), `outline`, `object-fit` (no `object-position`), `text-overflow: ellipsis`. Custom properties use persistent chained `Arc<CustomProps>` (no per-element full map clone); rule bucketing includes attribute/`:root`/`:is`/`:where` keys with candidate dedup and per-pass media precompute. Parser must recover from malformed top-level declarations without dropping later rules (FontAwesome fixture parses 710 rules). Logical margin/padding properties map to physical left/right/top/bottom for horizontal-tb LTR.
- Inline `<svg>` is a replaced layout leaf decoded via resvg (`svg` feature with `text` + `system-fonts`); `<text>` uses system fonts and root `currentColor` is resolved, but external document CSS and registered web fonts are not passed to resvg. Background painting supports linear/radial/repeating gradients and URL images with repeat/size/position; layered backgrounds share one repeat/size/position and lack per-layer longhands/`background-clip`/`background-origin`.
- Layout invariants: inline positioned containing blocks use inline fragment rects; `content_size` is clip-aware; flex items apply automatic min-content minimums where appropriate; mixed inline/block children are wrapped after blockification; block children inside inline wrappers lay out at containing-block width; grid auto tracks use min-content bases, max-content limits, auto stretch; empty `content:""` pseudo boxes generated; transparent buttons must not get a paint fallback fill; text boxes do not inherit positioning/out-of-flow from parents.
- Out of scope/deferred: CSS keyframes/animation timeline/Web Animations API, contenteditable/popover, manual slot assignment/`slot.assign`/real `delegatesFocus`/`::part`/`exportparts`/shadow `<link>`/`@import`/`clonable`/`serializable`/`getHTML`, full form constraint validation (step/tooLong/tooShort/badInput/radio lists/FACE), WebAssembly/WebGL/WebGPU/WebRTC/media-MSE/Service Worker/IndexedDB/Web Push/`crypto.subtle`, extensions/devtools, full WPT/iframe conformance. Frames are a standards-first subset (ADR-0007): no frame scrollbars, `noresize`/`scrolling` ignored, child `<select>` overlay not drawn, sandbox only 4 flags, `X-Frame-Options: ALLOW-FROM` ignored, `noframes` always hidden, joint session history approximated (child navigation does not push top-level history), no per-frame process isolation. GitHub SSR works well; JS-enabled hydration is blocked by the 32 MB default heap and React commit recursion/timeout; blood-lang Canvas 2D composites but heavy effects hit the watchdog; YouTube default is a static skeleton, video out of scope.
- Security details: `document.cookie` shares `NetClient`'s single `CookieJar` with the network (HttpOnly invisible/unsettable from script, non-session cookies persist to SQLite, session cookies stay in memory, `SameSite=None` requires `Secure`, small public-suffix list). CORS for `fetch`/XHR/modules is centralized in `browser-net` (`CorsRequest`/`CorsMode`/`CredentialsMode`, preflight cache bounded 256/`Access-Control-Max-Age` ≤ 7200 s, credentials/redirect/opaque no-cors; CORS responses bypass shared HTTP cache). Frame `referrerpolicy=no-referrer` suppresses `source_url` too. Inline SVG resvg decoding disables external document CSS/web fonts and external href resolution.

## Key Directories

|Path|Purpose|
|---|---|
|`crates/browser-common/`|Shared types, IPC, errors, session, security, geometry, memory, url|
|`crates/browser-platform/`|OS integration behind `cfg(target_os)` (dirs, clipboard, file dialog, memory, open, theme)|
|`crates/browser-dom/`|Arena DOM, shadow roots/flat-tree/slot helpers, template content, dirty generation|
|`crates/browser-html/`|HTML tokenizer/tree builder (incl. declarative Shadow DOM), minimal XML parser|
|`crates/browser-css/`|CSS parser, selectors/cascade, Shadow DOM scoping, `StyleIndex`|
|`crates/browser-blocker/`|Content-blocking rules/engine, built-in rules (`assets/builtin_rules.txt`)|
|`crates/browser-storage/`|SQLite persistence + config|
|`crates/browser-net/`|HTTP/TLS, cache, cookies, CORS, CSP, XFO, downloads|
|`crates/browser-gfx/`|Display lists, rasterizer, text/shaping, image cache, canvas backend, PNG encode, WOFF decode|
|`crates/browser-layout/`|Box tree, layout (flex/grid/sticky/fixed/frameset), paint, hit testing|
|`crates/browser-js/`|`JsEngine` abstraction, `bootstrap.js` Web platform subset, optional QuickJS bridge|
|`crates/browser-engine/`|Per-tab `PageEngine`, `TabWorker`, frame tree, child JS realms, selection/copy, forms, headless, web fonts|
|`crates/browser-ui/`|Winit-independent chrome UI|
|`crates/browser-app/`|Binary, window loop, tabs, composition, CLI|
|`docs/`|Japanese normative specs `01`–`09` + `adr/` (0001–0007)|
|`docs/adr/`|Decision records: 0005 web fonts, 0006 web platform subset, 0007 frames|
|`scripts/bench.sh`|Local benchmark + binary size + optional GUI RSS hint|
|`scripts/package.sh`|Local packaging: macOS `.app` + `.app.tar.gz`, Linux AppDir + `.tar.gz` (optional `.AppImage`)|
|`.github/workflows/`|CI (`ci.yml`) and release (`release.yml`)|
|`crates/browser-engine/tests/fixtures/`|HTML/CSS/PNG/WOFF fixtures + local corpus|
|`crates/browser-css/tests/fixtures/`|`font-awesome-min.css` parser-recovery fixture|
|`crates/browser-gfx/tests/fixtures/`|`Abel.google.woff2` + OFL license|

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
cargo clippy --workspace --all-targets --no-default-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
cargo test -p browser-layout
cargo test -p browser-engine --test engine_tests <name>
cargo test -p browser-engine --test frames_tests
cargo test -p browser-gfx --test viewport
cargo test -p browser-engine --test rendering_tests --test sticky_tests
cargo test -p browser-engine --test webfont_tests --test scroll_perf_tests
cargo test -p browser-engine --features js-engine --test js_tests
cargo test -p browser-net

# Benchmarks / local packaging
scripts/bench.sh                # BENCH_FIXTURE=<path> selects fixture
scripts/package.sh [macos|linux] [--skip-build]  # local package: macOS .app + .app.tar.gz, Linux AppDir + .tar.gz (optional .AppImage)
```

- `cargo nextest` is available in the Nix devShell, but CI uses `cargo test`.
- Nix provides only a devShell (no package outputs).
- GUI runs need Wayland/X11 or `xvfb`; headless modes need no display.
- CLI (`crates/browser-app/src/cli.rs`, manual parser, no clap): `--headless-render <OUT.png>`, `--dump-dom`, `--dump-layout`, `--window-size <WxH>` (GUI default 1200x800; headless default 1024x768, explicit value used directly), `--zoom <FACTOR>` (default 1.0, finite > 0), `--version`/`-V`, `--help`/`-h`, `--` ends options. Headless modes require positional input; usage errors exit 2; missing path-like inputs error instead of search fallback.

## Code Conventions & Common Patterns

- **Edition/toolchain:** Rust edition 2024, `rust-version = "1.92"`, resolver 2; workspace deps exact-pinned (`=x.y.z`); `Cargo.lock` v4 committed; no `.cargo/config.toml`, vendoring, or `build.rs`.
- **Errors:** per-crate `thiserror` enums (`BlockerError`, `NetError`, `GfxError`, `JsError`, `CssError`, `StorageError`, `ConfigError`, `EngineError`, `LoadError`/`BrowserError`); `anyhow` only in `browser-app`; `headless.rs` returns `Result<_, String>`.
- **Panics:** no `.unwrap()`, `.expect()`, or `panic!` in production; workspace clippy warns (`unwrap_used`, `expect_used`, `panic`) and CI `-D warnings` makes fatal. Tests opt in with `#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]`. Use poison recovery `unwrap_or_else(|p| p.into_inner())`, saturating/checked arithmetic, finite/clamp guards.
- **Unsafe:** `#![forbid(unsafe_code)]` on 12 library crates; `browser-js` uses `#![cfg_attr(not(feature = "js-engine"), forbid(unsafe_code))]` with scoped unsafe only in `quickjs.rs` (`HostScope`/`with_host` erased host under `js-engine`); `browser-app` is `#![deny(unsafe_code)]` with one `#[allow(unsafe_code)]` mimalloc FFI + `#[ctor::ctor(unsafe)]`.
- **Threading:** never block the winit main thread on heavy parsing or synchronous I/O; one OS thread per tab (`TabWorker`, std mpsc + 50 ms `recv_timeout`, `catch_unwind`); `NetClient` 2-worker Tokio runtime named `browser-net`; `PageEngine` intentionally `!Send`; `Storage` is `Send` but not `Sync`, shared as `Arc<Mutex<Storage>>`.
- **Traits/DI:** `JsEngine`, `DomHostBridge`, `ContentBlocker`, `ImageResolver`, `CanvasBackend`, `MemoryUsage`; inject via constructors/builders (`EngineConfig::with_*`, `NetClient::with_blocker`/`with_storage`, `create_engine`).
- **Data representation:** arena DOM (`Vec<Node>`, `NodeId(u32)`, `Atom(u32)`), `Arc<ComputedStyle>`, persistent chained `Arc<CustomProps>`; `rustc_hash` (`FxHashMap`/`FxHashSet`), `smallvec`, `bitflags`; serde only at IPC/session/config/net-cache/display-list boundaries.
- **Modules/docs:** private submodules with curated `pub use` in `lib.rs`; `//!` crate docs; rustdoc referencing `docs/NN §...`; embedded assets via `include_str!` (`builtin_rules.txt`, `ua.css`, `bootstrap.js`).
- **Features:** `browser-app` default `js-engine` → `browser-engine/js-engine` → `browser-js/js-engine` (`rquickjs`); engine/js default off; `browser-gfx` default `svg` (`resvg` text+system-fonts); WOFF2 via always-on `wuff`; `--no-default-features` disables JS only.
- **Observability:** `tracing` in app/engine/net; default `warn` (`RUST_LOG` override via `EnvFilter`).
- **Platform/identifiers:** keep `cfg(target_os)` in `browser-platform` (minor Unix DB-permission exception in `browser-storage/src/db.rs`); centralize identifiers in `browser_common::app_info`.
- **Defensive limits:** HTML 32 MiB; DOM 500k nodes/512 depth; CSS 10 MiB/100k rules; image 64 MiB/16384 px; frame/window 16384 px (`MAX_FRAME_DIMENSION` aligned with compose's `MAX_WINDOW_DIMENSION`, 64 MiPixel cap); child frames 16/32, depth 8, 8 MiB HTML/frame, 1 MiB `srcdoc`, 16 MiB total, 100k/250k DOM/layout/display items, 8 s eager deadline, 10 s offscreen trim; child JS 4 MiB default (4–8 MiB), max 4 JS frames, 16 MiB pool, tab total 32 MiB; canvas commit 64 MiB/16384 px (base64 bridge, same for `toDataURL`/`toBlob`); CORS preflight 256 entries / `Access-Control-Max-Age` ≤ 7200 s; scroll tile cache adaptive 64–256 MiB; web font cache 8 MiB; glyph cache 8 MiB; shaping cache 4096 entries/4 MiB; scaled image cache half image budget; gzip 64 MiB; 10 redirects; JS watchdog base + proportional source budget (1 ms/512 B, max 8 s), 3 timeouts/load or OOM disables JS; blocker 500k rules; XML serialize 20k/1 MiB. Preserve clamping/caps.

## Important Files

- Workspace/build: `Cargo.toml`, `Cargo.lock`, `flake.nix`, `flake.lock`, `.envrc`, `.github/workflows/ci.yml`, `.github/workflows/release.yml`, `LICENSE-MIT`, `LICENSE-APACHE`, `scripts/bench.sh`, `scripts/package.sh`.
- App/UI: `crates/browser-app/src/{main,app,tabs,session,compose,cli}.rs`; `crates/browser-ui/src/{ui,state,render}.rs`.
- Engine: `crates/browser-engine/src/{lib,page,worker,load,interact,js_host,config,frames,headless,snapshot,forms}.rs`; tests in `crates/browser-engine/tests/`.
- Common/shared: `crates/browser-common/src/{ipc,error,session,ids,security,geometry,memory,url}.rs`.
- DOM/HTML/CSS/layout/gfx: `crates/browser-dom/src/{tree,serialize,interner}.rs`; `crates/browser-html/src/{lib,treebuilder,xml}.rs`; `crates/browser-css/src/{parser,style,selector,properties}.rs`; `crates/browser-layout/src/{lib,boxtree,paint,flex,grid,frameset,inspect,util}.rs`; `crates/browser-gfx/src/{display_list,raster,text,image,webfont}.rs`; `crates/browser-gfx/tests/viewport.rs`.
- Network/blocker/JS/storage/platform: `crates/browser-net/src/{client,request,cors,cookies,transport,cache,csp,xfo,download,error}.rs`; `crates/browser-blocker/src/lib.rs`; `crates/browser-js/src/{engine,bridge,quickjs,bootstrap.js,types}.rs`; `crates/browser-storage/src/{db,config}.rs`; `crates/browser-platform/src/lib.rs` (`dirs`/`memory`/`open`/`theme`).
- Normative docs: `docs/02-architecture.md`, `docs/08-platform-and-build.md`, `docs/09-roadmap-and-testing.md`, all `docs/01`–`09` and `docs/adr/` (`0005-web-fonts.md`, `0006-web-platform-dom-shadow-cors.md`, `0007-lightweight-web-standards-and-frames.md`).
- Fixtures/assets: `crates/browser-engine/tests/fixtures/{basic.html,forms.html,fragments.html,Inter-Regular.woff,corpus/}`; `crates/browser-css/tests/fixtures/font-awesome-min.css`; `crates/browser-gfx/tests/fixtures/Abel.google.woff2`; embedded `crates/browser-blocker/assets/builtin_rules.txt`, `crates/browser-css/assets/ua.css`, `crates/browser-js/src/bootstrap.js`.
- Docs staleness: `docs/02` DAG/thread model, `docs/08` font/theme and CI matrix, `docs/09` test/binary-size counts are dated or stale; `Cargo.toml`/source authoritative.

## Runtime/Tooling Preferences

- Nix devShell (`flake.nix`, flakelight + rust-overlay; nixpkgs `nixos-26.05`; systems x86_64/aarch64 Linux+Darwin): stable Rust (`rust-src`, `clippy`, `rustfmt`), `pkg-config`, `cargo-nextest`, `sqlite`, `nodejs`; Linux adds `wayland`, `libxkbcommon`, `libx11`, `libxcursor`, `libxi`, `libxrandr`, `fontconfig`, `freetype` and sets `LD_LIBRARY_PATH` via `shellHook`. DevShell only; use `direnv allow` or `nix develop`.
- Native C compiler required for bundled `rusqlite`, optional `rquickjs`, and `mimalloc`; TLS is pure Rust `rustls` + `ring` (no OpenSSL).
- Release profile: `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "unwind"` (required for per-tab `catch_unwind`).
- Platforms: Linux Tier 1 (Wayland preferred + X11 fallback; display libs dlopen at runtime; official binaries Ubuntu 24.04, glibc ≥ 2.39), macOS Tier 1 (AppKit event loop on main thread; unsigned/not notarized; `xattr -d com.apple.quarantine ./browser` if needed), Windows Tier 2/future.
- GUI needs Wayland/X11 (or Xvfb) or macOS display; headless modes need no display and disable disk HTTP cache. All tests must be headless and external-network-independent.
- WSLg: use X11 via `env -u WAYLAND_DISPLAY DISPLAY=:0 ./target/release/browser ...`; 4K scale double-application workaround `WINIT_X11_SCALE_FACTOR=1`.
- Env vars: `XDG_CONFIG_HOME`/`XDG_DATA_HOME`/`XDG_CACHE_HOME`/`XDG_DOWNLOAD_DIR` + `HOME` (`browser-platform/src/dirs.rs`); `COLORSCHEME` then `GTK_THEME` (`theme.rs`); `RUST_LOG` (`tracing_subscriber::EnvFilter`, default `warn`). No custom `BROWSER_*` env vars (except `BROWSER_BIN` / `BROWSER_TARGET_TRIPLE` consumed by `scripts/package.sh`).
- CI (`.github/workflows/ci.yml`): triggers push `main`, PR, manual; `fmt` job (`cargo fmt --all -- --check`); `check` matrix `ubuntu-24.04` + `macos-15`: clippy all-features `-D warnings` (both), clippy no-default-features (Linux only), tests all-features and no-default-features (both), release build `--locked -p browser-app` (both), packaging smoke test immediately after the all-features release build (before Linux no-JS build) via `scripts/package.sh --skip-build`, no-default release (Linux only), `./target/release/browser --version` smoke, Linux binary size report. No Windows CI, GUI/Xvfb test job, or benchmark job.
- Release (`.github/workflows/release.yml`): on `v*` tags/manual; native runners build 4 targets (`x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-apple-darwin`); packages `browser-<version>-<target>.tar.gz` with `LICENSE-MIT`/`LICENSE-APACHE`, then runs `scripts/package.sh macos --skip-build` / `linux --skip-build` with `BROWSER_BIN`/`BROWSER_TARGET_TRIPLE` to produce `.app.tar.gz` / `.AppDir.tar.gz` (+ optional `.AppImage`); uploads all artifacts and includes them in `SHA256SUMS`; publishes via `gh` release. Version check greps `Browser <VERSION>`.
- Release binary size: 12,576,720 bytes (~12.6 MB), SHA-256 `f7973931…`, measured locally on macOS arm64 on the final scrollbar worktree at HEAD `6a0b622` (2026-12-30); pre-scrollbar 2026-12-30 builds were 12,560,160 bytes (`ad2775af…`) and 12,493,984 bytes (`c3ecaa37…`), and the 15,947,072-byte figure in docs/09 is the 2026-12-28 record; re-measure with `scripts/bench.sh`.
- Local packaging: `scripts/package.sh [macos|linux] [--skip-build]` builds macOS `.app` + `.app.tar.gz` or Linux `.AppDir` + `.tar.gz` (optional `.AppImage`) into `dist/`; `BROWSER_BIN` overrides the binary path and `BROWSER_TARGET_TRIPLE` overrides the artifact target triple.
- `cargo-nextest` available in devShell; CI uses `cargo test`. `Cargo.toml` is authoritative over stale `docs/08-platform-and-build.md` (e.g., release profile, feature defaults, fonts via `cosmic-text` not `fontdb`, theme via env vars not portal, flake includes `nodejs`).

## Testing & QA

- Standard `cargo test` only; no `insta`, `proptest`, `tempfile`, `criterion`, `assert_cmd`, or mock HTTP crates. Dev-deps limited to `serde_json` (common, gfx), workspace crates (`browser-blocker`, `browser-html`), and `hyper` with `server` feature (net).
- Inline `#[cfg(test)]` modules in most crates (`browser-app`, `browser-blocker`, `browser-common`, `browser-css`, `browser-dom`, `browser-engine`, `browser-gfx`, `browser-html`, `browser-js`, `browser-layout`, `browser-net`, `browser-platform`, `browser-storage`), plus `src/tests.rs` in blocker/dom/html/js/net. `browser-common`/`browser-storage` have inline tests only.
- Integration tests: `crates/browser-engine/tests/{engine_tests,frames_tests,js_tests,rendering_tests,sticky_tests,scroll_perf_tests,webfont_tests,headless_input_tests,corpus_tests,robustness_tests,static_render_tests}.rs`; `crates/browser-layout/tests/{layout,more,frames}.rs`; `crates/browser-css/tests/{cascade,selectors}.rs`; `crates/browser-gfx/tests/{graphics,viewport}.rs`; `crates/browser-ui/tests/chrome_ui.rs`.
- Helpers/fixtures: `crates/browser-engine/tests/support/mod.rs` (`TestServer` on `127.0.0.1:0`, `TestResponse`, `RecordedRequest`, `make_net`, `make_engine`, `fixture_path`/`url`/`text`, `node_center`, `last_frame`, `pixel`, `has_event`); `crates/browser-engine/tests/fixtures/` (`basic.html`, `forms.html`, `fragments.html`, `long.html`, `find.html`, `malformed.html`, `style.css`, `imported.css`, `red.png`, `js_*.html`, `Inter-Regular.woff`, `corpus/`); `crates/browser-css/tests/fixtures/font-awesome-min.css`; `crates/browser-gfx/tests/fixtures/Abel.google.woff2`, `Abel-OFL.txt`.
- Feature gating: `crates/browser-engine/tests/js_tests.rs` starts with `#![cfg(feature = "js-engine")]`; `frames_tests.rs` has 20 tests individually gated on `js-engine`; `browser-js/src/tests.rs` `quickjs_tests` gated; run JS tests with `--features js-engine` or `--all-features`.
- Conventions: no `#[tokio::test]`; build a manual current-thread Tokio runtime + `block_on`; engine tests use std `TcpListener` `TestServer`; network tests use loopback hyper server on `127.0.0.1:0`; use local `TempDir` helpers under `std::env::temp_dir()` instead of `tempfile`; no `#[ignore]`, golden/snapshot expected files, reftest harness, coverage thresholds, or runnable doctests; robustness fuzzing is a deterministic LCG in `robustness_tests.rs`.
- Test counts in `docs/09` (e.g. 838 all-features / 740 no-default) are dated snapshots; re-run to verify. `crates/browser-engine/src/frames.rs` has no inline tests (tests are in `frames_tests.rs`, `browser-layout/src/frameset.rs`, `browser-gfx/tests/viewport.rs`).
- Focused commands are listed under Development Commands; full gate is the CI sequence above (fmt, clippy both feature sets, tests both feature sets, release build + `--version` smoke).
- UI changes: verify the actual surface (GUI via Wayland/X11/Xvfb or macOS display; headless `--headless-render`/`--dump-dom`/`--dump-layout` for automation).
