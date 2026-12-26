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
4. Pipeline: HTML parse → CSS cascade (including `@font-face` collection/fetch/registration) → layout → display list → rasterize.
5. Worker emits `EngineToUi::FrameReady`; the app composites the page + cached disjoint chrome overlay regions directly into softbuffer's `u32` buffer (`compose_into_u32`, with `compose_into_u32_opaque_page` branch-free fast path) and presents. Frames from old geometry are rejected (`page_frame_matches_geometry`) rather than clipped; resize bursts keep the old frame until the coalesced resize completes.
6. Scrolling uses a content-anchored physical tile cache (`ScrollTileCache`: 256×128 tiles, adaptive 64–256 MiB LRU budget = max visible tile grid + 2 spare rows, clamped; `ScrollTileStats` telemetry). Missing tiles render as contiguous rectangles/strips (`render_static_region_pixels` with `RenderPass::StaticOnly`) and slice; fractional scroll snaps to physical pixels; full paints seed static tiles. Sticky/fixed content is a display-list overlay (`PushSticky`/`PushFixed`), excluded from static tiles and composited from a cached overlay layer (`render_overlay_layer`/`composite_overlay_layer`, exact direct fallback); hit testing and anchor scroll offsets account for it. Wheel bursts coalesce in the app (`ScrollAccumulator`) and worker (`merge_queued_scrolls`).
7. Resize, pointer-move, and hover bursts coalesce (`pending_resize`/`flush_pending_resize`, worker `merge_queued_resizes`/`merge_queued_pointer_moves`); hidden tabs defer layout/raster until visible; hover changes apply on tick and skip layout/paint when computed styles are unchanged; GUI workers set `set_retain_last_frame(false)`.
8. Headless CLI modes bypass windowing entirely.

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
- `transform`/`transform-origin` are visual-only (`PushTransform` in paint + inverse in hit testing); never mutate layout rects. Hit testing applies sticky/fixed translations, transforms, and clip escape for absolute/fixed descendants (e.g. hover submenus escaping header `overflow`).
- Sticky/fixed content must never be baked into content-anchored scroll tiles: static tiles use `RenderPass::StaticOnly`; overlay bounds/signature changes invalidate the cached overlay layer. Anchor scrolling subtracts `sticky_top_extent()`.
- Scroll tile budget is adaptive `clamp(64 MiB, 256 MiB, max visible grid + 2 spare rows)`; fractional scroll snaps to physical pixels; full paints seed static tiles; GUI workers disable `last_frame` retention.
- Web fonts: WOFF1 + raw TTF/OTF only; WOFF2 is skipped in favor of the next `src`/system fallback. Fetch via `NetClient` (CSP/blocker/cancel/HTTP cache), decode with `browser-gfx::decode_woff1`, register with `TextEngine::register_web_font`, and track per-stylesheet base URLs (external/`@import`/`<style>`). `general.load_web_fonts` defaults true; `memory.web_font_cache_mb` defaults 8 MiB. See ADR-0005.
- CSS parser must recover from malformed top-level declarations without dropping later rules (FontAwesome fixture parses 710 rules). Logical margin/padding properties map to physical left/right/top/bottom for horizontal-tb LTR.
- `<button>` stays a form control (`FormControlState`) while laying out/painting its DOM children and pseudo-elements; do not duplicate a native label.
- Hidden tabs keep DOM/JS current on tick but defer style/layout/raster; resize frames omit expensive memory reports; stale frames are rejected by geometry; hover coalesces into tick and skips layout/paint when computed styles are unchanged.
- Per-tab `catch_unwind` requires `panic = "unwind"`; do not change it.
- JS calls are synchronous; `DomHostBridge` is not re-entrant; JS navigation/history/title changes are queued as `NavRequest` and applied after dispatch. DOM support includes `keyup` dispatch, `Node.innerText` fallback to `textContent`, `Node.cloneNode`, scoped `querySelector`/`querySelectorAll`, and `getAttributeNames`.
- Pinned tabs form a prefix of the tab strip: pinning inserts after existing pinned tabs, unpinning moves to the start of the unpinned suffix, and drag reorder (`MoveTabTo`) stays within the pinned or unpinned section.
- The web→`file:`/`about:` guard covers direct links, Ctrl/middle-click new tabs, and JS navigations; `history.pushState`/`replaceState` require the same origin. `site_key()` returns `file://` for local pages so per-site JS settings/toggles work; the default `allowlist` blocks local site JS until enabled per-site.
- `<input type="file">` stores the picked path in `FormControlState::Text { input_type: "file" }`; it emits `OpenFileDialog`, receives `FileInputResult`, and submits a multipart file part.
- New IPC: `OpenFileDialog`, `FileInputResult`, `CaptureSnapshot`, `StartDownload.tab_id`, `LoadFailed.security`, `LoadFinished.same_document`.

## Key Directories

| Path | Purpose |
|---|---|
| `crates/browser-common/` | Shared types, IPC, errors, session, geometry, security, memory |
| `crates/browser-platform/` | OS-specific platform integration behind `cfg(target_os)` |
| `crates/browser-dom/` | Arena DOM and dirty-generation tracking |
| `crates/browser-html/` | HTML tokenizer and tree builder |
| `crates/browser-css/` | CSS parser, selectors, cascade |
| `crates/browser-blocker/` | Content blocking and built-in rules |
| `crates/browser-storage/` | SQLite persistence and configuration |
| `crates/browser-net/` | HTTP/TLS, cache, cookies, CSP, downloads |
| `crates/browser-gfx/` | Display lists, rasterization, text, image cache, canvas backend, WOFF1 decode (`webfont.rs`) |
| `crates/browser-layout/` | Box tree, layout (flex/grid/sticky/fixed), paint, hit testing |
| `crates/browser-js/` | JS engine abstraction and optional QuickJS implementation |
| `crates/browser-engine/` | Per-tab `PageEngine`, `TabWorker`, headless helpers, web font loading, fixtures |
| `crates/browser-ui/` | Winit-independent browser chrome UI |
| `crates/browser-app/` | Binary entry point, window loop, tabs, composition, CLI |
| `docs/` | Japanese normative specs `01`–`09` and `adr/` decision records (incl. ADR-0005 web fonts) |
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
- **Data representation:** arena DOM and `Arc<ComputedStyle>`; file input values live in `FormControlState::Text` with `input_type = "file"`; serde only at IPC/session/config/cache/display-list boundaries. Hot paths use `rustc_hash`, `smallvec`, `bitflags`.
- **Observability:** `tracing` with `RUST_LOG` (default `warn`).
- **Defensive limits:** HTML 32MB; DOM depth 512 / 500k nodes; CSS 10MB; image 64MB / 16384px; frame/window 16_384px (`MAX_FRAME_DIMENSION` aligned with compose's `MAX_WINDOW_DIMENSION`, 64 MiPixel cap); scroll tile cache adaptive 64–256 MiB (max visible grid + 2 spare rows); web font cache 8 MiB; glyph cache 8 MiB; shaping cache 4096 entries / 4 MiB; scaled image cache half the image budget; gzip 64MB; 10 redirects. Preserve defensive clamping and caps.
- **Security:** blocker runs before requests; host allowlist overrides; web pages cannot navigate to `file:`/`about:` (including Ctrl/middle-click new tabs and JS navigation); `pushState`/`replaceState` are same-origin; enforce CSP; never disable TLS verification; use SQL bound parameters; exclude password drafts from session snapshots; create DB with `0600`; SQLite uses WAL, `foreign_keys`, and `PRAGMA user_version`.
- **Window/resize:** Wayland maximized/fullscreen configures reporting 0x0 or stale sizes fall back to monitor size minus decorations; `ScaleFactorChanged` preserves logical size until the following `Resized`; resize coalesces in app/worker, stale frames are rejected by geometry, hidden tabs defer layout/raster, and crash recovery keeps the latest viewport/scale; physical sizes use `round`. WSLg X11 4K scale trap workaround is `WINIT_X11_SCALE_FACTOR=1`.
- **Modules/docs:** private submodules with curated `pub use`; public items carry rustdoc referencing `docs/NN §...`.
- **Platform/identifiers:** keep `cfg(target_os)` in `browser-platform` (minor Unix DB-permission exception); centralize identifiers in `browser_common::app_info`.
- **Forbidden crates (full-scratch policy):** `html5ever`, `markup5ever`, `kuchiki`, `cssparser`, `selectors`, `lightningcss`, `taffy`, `stylo`, `servo`, `wry`, `webkit2gtk`, `v8`, `rusty_v8`, `mozjs`, `openssl-sys`, `gtk4`, `qt`, `skia-safe`, `cef`. Never commit EasyList/EasyPrivacy lists.

## Important Files

- Workspace/build: `Cargo.toml`, `Cargo.lock`, `flake.nix`, `.github/workflows/ci.yml`, `scripts/bench.sh`.
- Shared/app: `crates/browser-common/src/{ipc,error,session,ids,security,geometry,memory,url}.rs`; `crates/browser-app/src/{main,app,tabs,session,compose,cli}.rs`.
- Engine/UI: `crates/browser-engine/src/{lib,page,worker,load,interact,js_host,config,headless,snapshot,forms}.rs`; `crates/browser-ui/src/{ui,state,render}.rs`; engine tests `crates/browser-engine/tests/{rendering_tests,sticky_tests,webfont_tests,scroll_perf_tests}.rs`.
- DOM/HTML/CSS/layout/gfx: `crates/browser-dom/src/tree.rs`; `crates/browser-html/src/lib.rs`; `crates/browser-css/src/{parser,style,selector,properties}.rs`; `crates/browser-layout/src/{lib,boxtree,paint,flex,grid,inspect,util}.rs`; `crates/browser-gfx/src/{display_list,raster,text,image,webfont}.rs`.
- Network/blocker/JS/storage/platform: `crates/browser-net/src/{client,request,transport,cache,cookies,csp,download,error}.rs`; `crates/browser-blocker/src/lib.rs`; `crates/browser-js/src/{engine,bridge,quickjs}.rs`; `crates/browser-storage/src/{db,config}.rs`; `crates/browser-platform/src/lib.rs`.
- Normative docs: `docs/02-architecture.md`, `docs/08-platform-and-build.md`, `docs/09-roadmap-and-testing.md`, plus all `docs/01`–`09` and `docs/adr/` (including `docs/adr/0005-web-fonts.md`). Fixtures: `crates/browser-css/tests/fixtures/font-awesome-min.css`, `crates/browser-engine/tests/fixtures/Inter-Regular.woff`.

## Runtime/Tooling Preferences

- Cargo workspace with 14 members; `Cargo.lock` v4 is committed. Workspace dependencies are exact-pinned (`=x.y.z`). No `.cargo/config.toml`, vendoring, or `build.rs`.
- Feature chain: `browser-app` default `js-engine` → `browser-engine/js-engine` → `browser-js/js-engine` (`rquickjs`, QuickJS-ng). `browser-engine` and `browser-js` have default features off. `browser-gfx` default `svg` enables `resvg`.
- `--no-default-features` on `browser-app` disables JS only; `browser-gfx` SVG stays enabled through dependency defaults.
- Release profile: `opt-level = "s"`, `lto = "fat"`, `codegen-units = 1`, `strip = "symbols"`, `panic = "unwind"` (required for per-tab isolation).
- Nix flake uses flakelight + rust-overlay: stable Rust (rust-src/clippy/rustfmt), pkg-config, cargo-nextest, sqlite, nodejs; Linux adds wayland, libxkbcommon, libx11, libxcursor, libxi, libxrandr, fontconfig, freetype and `LD_LIBRARY_PATH` setup.
- Native C compiler required for bundled `rusqlite`, optional `rquickjs`, and `mimalloc`. TLS is pure Rust `rustls` + `ring`; no OpenSSL.
- Runtime environment uses standard XDG variables/`HOME` and `COLORSCHEME`/`GTK_THEME`; there are no custom `BROWSER_*` variables.
- `Cargo.toml` is authoritative over stale prose in `docs/08-platform-and-build.md` (e.g. release profile, `js-engine` defaults).

## Testing & QA

- Standard `cargo test` only; no `insta`, `proptest`, `tempfile`, or `criterion`.
- Unit tests live inline under `#[cfg(test)]` or in `src/tests.rs`. Integration tests live in `crates/*/tests/*.rs`: CSS cascade/selectors (incl. `font-awesome-min.css` recovery), layout (flex/grid/button/transform), graphics, UI `chrome_ui`, and engine `engine_tests`, `corpus_tests`, `robustness_tests`, `scroll_perf_tests`, `rendering_tests`, `sticky_tests`, `webfont_tests`, `headless_input_tests`, `js_tests`, with helpers in `tests/support/mod.rs` and fixtures/corpus in `tests/fixtures/` (including `fragments.html` and `Inter-Regular.woff`).
- Focused tests cover scroll tile cache parity/adaptive 4K budget/strip rendering, sticky/fixed overlay parity/hit testing/anchor offsets, Back/Forward anchor scroll restore, web font WOFF1 fallback/registration/budget, direct `u32` composition and opaque fast path, hidden-tab deferral, hover coalescing/submenu clip escape, resize coalescing/stale frames, Wayland maximized resize fallback, live session/undo snapshots, crash recovery viewport/scale, file upload/multipart, pinned ordering, error-page history, JS keyup/innerText/cloneNode/scoped selectors/navigation guards, and UI blur/drag/paste.
- No golden/snapshot expected files, reftest harness, runnable doctests, coverage thresholds, or ignored tests.
- Network tests use local loopback servers (`browser-net/src/tests.rs`, engine support `TestServer`). Use a manual Tokio runtime + `block_on`; do not use `#[tokio::test]`. Use local `TempDir` helpers under `std::env::temp_dir()` instead of `tempfile`.
- `browser-net` tests use real sleeps and are slower/timing-sensitive; worker tests wait up to 10–20s.
- `crates/browser-engine/tests/js_tests.rs` is gated with `#![cfg(feature = "js-engine")]`; run with `--features js-engine` or `--all-features`. Web font tests use `fixtures/Inter-Regular.woff` and skip WOFF2 via `@font-face` fallback.
- CI (`.github/workflows/ci.yml`, Ubuntu + macOS on pushes to `main` and PRs): `cargo fmt --all -- --check`; clippy with `-D warnings`; `cargo test --workspace --all-features`; release builds with default and `--no-default-features`; Linux reports `ls -l target/release/browser` size only.
- No Windows CI, GUI/Xvfb test job, or benchmark job. All tests must run headless without external network access.
- `scripts/bench.sh` runs blocker bench + headless render timing + binary size + optional GUI RSS hint. `crates/browser-blocker/examples/bench.rs` is the manual release benchmark.
