# 08. プラットフォーム対応・ビルド・開発環境設計

## 1. プラットフォーム抽象化層（`browser-platform`）

Linux・macOS（および将来の Windows）間の OS 差異をすべて `browser-platform` クレートに閉じ込め、他クレートに `#[cfg(target_os = "...")]` が散らばらないようにする。

### 1.1 `Platform` 抽象の責務一覧

| 機能領域 | Linux (Tier 1) | macOS (Tier 1) | Windows (将来 Tier 2) |
| --- | --- | --- | --- |
| **ウィンドウ & 入力** | `winit` (Wayland 優先 + X11 フォールバック) | `winit` (AppKit / Cocoa) | `winit` (Win32) |
| **フレーム転送** | `softbuffer` (Wayland shm / X11 MIT-SHM) | `softbuffer` (CoreGraphics / CALayer) | `softbuffer` (GDI / Win32) |
| **HiDPI スケーリング** | Wayland fractional scale / X11 DPI | Retina `scale_factor` (2.0 等) | Per-Monitor DPI v2 |
| **フォント探索** | `fontdb` + `fontconfig` | `fontdb` + CoreText / システムフォント | `fontdb` + DirectWrite |
| **標準ディレクトリ** | XDG (`~/.config`, `~/.local/share`, `~/.cache`) | `~/Library/Application Support`, `~/Library/Caches` | `%APPDATA%`, `%LOCALAPPDATA%` |
| **主修飾キー (`Mod`)** | `Ctrl` | `Cmd` (`Super`) | `Ctrl` |
| **クリップボード** | `arboard` (Wayland / X11) | `arboard` (NSPasteboard) | `arboard` (Win32 Clipboard) |
| **ファイルダイアログ** | `rfd` (xdg-desktop-portal / GTK) | `rfd` (NSOpenPanel / NSSavePanel) | `rfd` (IFileDialog) |
| **OS テーマ検知** | `dark-light` / XDG Portal (`prefers-color-scheme`) | NSAppearance (`Dark` / `Light`) | Registry AppsUseLightTheme |
| **ディレクトリを開く** | `xdg-open` | `open` | `explorer` |
| **プロセス RSS 計測** | `/proc/self/statm` | `mach_task_info` (`TASK_VM_INFO`) | `GetProcessMemoryInfo` |

### 1.2 macOS 固有の設計注意点
- **メインスレッド制約**: macOS の AppKit はウィンドウイベントループを必ずプロセスのメインスレッド上で実行する必要がある。`browser-app` の `main()` がそのまま `winit` イベントループを所有し、Tokio ランタイムや Engine ワーカーはバックグラウンドスレッドで起動する。
- **Retina スケーリング**: 論理ピクセル（CSS `px`）と物理ピクセル（FrameBuffer）を厳格に分離し、`browser-layout` は常に論理ピクセル、`browser-gfx` ラスタライズ時のみ `scale_factor` を乗算して鮮明な文字・罫線を描画する。
- **慣性スクロール**: macOS トラックパッドの `MouseScrollDelta::PixelDelta` と Linux マウスホイールの `LineDelta` の両方を滑らかに処理する。

### 1.3 Linux 固有の設計注意点
- **Wayland / X11 両対応**: 開発環境・デスクトップ環境の多様性に対応するため、両バックエンドを有効化し、Wayland のクライアントサイドウィンドウ装飾（または `winit` 標準装飾）が破綻しないことを確認する。
- **日本語 IME**: `winit` の `WindowEvent::Ime(Preedit / Commit)` を通じて fcitx5 / ibus（Linux）および macOS 日本語 IM の変換中文字列（Preedit）をアドレスバーおよび `<input>` / `<textarea>` で正しく表示・確定できるようにする。

---

## 2. 開発環境設計（Nix `flake.nix`）

現在のリポジトリには `flakelight` + `rust-overlay` を用いた `flake.nix`（`x86_64-linux` / `aarch64-linux` / `x86_64-darwin` / `aarch64-darwin` 向け・`rust-bin.stable.latest.default`）が用意されている。これは開発シェル（devShell）のみを提供し、パッケージ出力は持たない。Linux (Wayland/X11/fontconfig) および macOS の開発環境を整える。

### `flake.nix` 構成方針

- **対象システム (`systems`)**: `[ "x86_64-linux" "aarch64-linux" "aarch64-darwin" "x86_64-darwin" ]` へ拡張
- **Rust ツールチェーン (`rust-overlay`)**:
  - `pkgs.rust-bin.stable.latest.default.override { extensions = [ "rust-src" "clippy" "rustfmt" ]; }`
- **共通パッケージ**:
  - `pkg-config`, `cargo-nextest`（高速テスト実行）, `sqlite`（デバッグ確認用）
- **Linux 追加パッケージ（`pkgs.lib.optionals pkgs.stdenv.isLinux [...]`）**:
  - `wayland`, `libxkbcommon`, `xorg.libX11`, `xorg.libXcursor`, `xorg.libXi`, `xorg.libXrandr`
  - `fontconfig`, `freetype`（システムフォント検索用）
  - `devShell.shellHook` または `env` で `LD_LIBRARY_PATH` に Wayland / XKB / X11 ライブラリパスを設定（動的ロードする `winit` のため）
- **macOS 追加パッケージ**:
  - nixpkgs の標準 Darwin ツールチェーン（AppKit, CoreGraphics, CoreText, Security 等の Apple SDK フレームワーク）を利用

---

## 3. Cargo Workspace ＆ リリース最適化プロファイル

### 3.1 ルート `Cargo.toml` 方針

```toml
[workspace]
resolver = "2"
members = [
    "crates/browser-common",
    "crates/browser-platform",
    "crates/browser-dom",
    "crates/browser-html",
    "crates/browser-css",
    "crates/browser-layout",
    "crates/browser-gfx",
    "crates/browser-blocker",
    "crates/browser-net",
    "crates/browser-js",
    "crates/browser-storage",
    "crates/browser-engine",
    "crates/browser-ui",
    "crates/browser-app",
]

[workspace.package]
edition = "2024"
rust-version = "1.92"
license = "MIT OR Apache-2.0"

[workspace.lints.clippy]
unwrap_used = "warn"
expect_used = "warn"
panic = "warn"
```

ビルド・実行環境とライセンスの補足:
- `rust-version = "1.92"` はロックされた依存クレート（`rfd 0.18` など）の MSRV に合わせた値（edition 2024）。
- Linux のビルドには C コンパイラ（`build-essential`）と `pkg-config`（推奨）のみ必要。`fontdb` の fontconfig 対応は pure Rust の `fontconfig-parser` を使い、`winit` / `softbuffer` は X11 / Wayland ライブラリを実行時に dlopen するため、X11 / Wayland / fontconfig / freetype の開発パッケージは不要。
- 生成バイナリが動的リンクするのは `libc` / `libm` / `libgcc_s` 程度。実行時は Wayland（`libwayland-client`、`libxkbcommon`）または X11（`libX11`、`libXcursor`、`libXi`、`libXrandr`）とシステムフォントが必要。
- 公式 Linux バイナリは Ubuntu 24.04 でビルドするため glibc 2.39 以上が必要。古いディストリビューションではソースからビルドする。
- ライセンスは `MIT OR Apache-2.0`。全文を `LICENSE-MIT` / `LICENSE-APACHE` に置き、Copyright (c) 2026 hnk。

### 3.1.1 アプリ識別子の一元管理（`browser_common::app_info`）
将来的なリネームコストをゼロにするため、以下の識別子は `browser_common::app_info` に集約し他クレートでハードコードしない：
- `BINARY_NAME = "browser"`
- `APP_NAME = "Browser"`
- `APP_ID = "dev.local.browser"`（macOS Bundle ID / Wayland `app_id`）
- `DIR_NAME = "browser"`（XDG / macOS 設定・データ・キャッシュディレクトリ名）
- `USER_AGENT = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"`（`[general] user_agent` で上書き可能）

### 3.1.2 グローバルアロケータ・ロギング・エラー規約
- **グローバルアロケータ（`mimalloc`）**: Linux の標準 `glibc malloc` はタブ解放後にアリーナメモリを OS へ返しにくく RSS が高止まりする問題がある。`browser-app` のバイナリで `mimalloc` を `#[global_allocator]` に設定し、タブサスペンド時に OS への物理メモリ返却を確実に行う。
- **ロギング**: 全クレート統一で `tracing` を使用（`browser-app` で `tracing-subscriber` 初期化、Release デフォルト `warn` レベルでホットパス負荷を排除）。
- **エラー型**: ライブラリクレートは `thiserror` による構造化エラーを返す（`browser-app` のトップレベルのみ `anyhow` 可）。

### 3.2 Feature Flags（軽量性維持）
- `js-engine`（`browser-app` のデフォルト: `true`。`browser-engine` / `browser-js` のデフォルトは `false`）: JS ランタイムをコンパイル時に完全除外した「超軽量 Static ビルド」も常に作成可能に保つ。
- `svg`（`browser-gfx` のデフォルト: `true`）: インライン SVG を resvg で描画する。resvg は `text` + `system-fonts` 機能を有効化しており、バイナリサイズに影響する。
- WOFF2 デコーダ（`wuff 0.2.10`）は `browser-gfx` の通常依存として常に含まれる。`--no-default-features` で無効になるのは JS のみで、SVG と WOFF2 は有効のまま。

### 3.3 バイナリサイズ＆速度最適化プロファイル

```toml
[profile.release]
opt-level = "s"        # バイナリサイズ優先（実ページ性能は別途で最適化）
lto = "fat"            # サイズ削減と最適化
codegen-units = 1      # 最適化最大化
strip = "symbols"      # デバッグシンボル除去
panic = "unwind"       # タブ境界の catch_unwind によるクラッシュ隔離を維持するため abort にしない
```

> 補足: `resvg` の `text` + `system-fonts` 機能と WOFF2 デコーダ（`wuff`）はリリースバイナリサイズを増やす。サイズ上限は目安であり、機能追加時はリリースビルドで計測する。

> [!IMPORTANT]
> `panic = "unwind"` を明示的に維持すること。`panic = "abort"` にすると、1 つのタブ内での予期せぬパニックを `catch_unwind` で捕捉できずブラウザ全体が終了してしまう。

---

## 4. 依存クレート選定基準＆禁止クレート（軽量性ガードレール）

### 4.1 禁止クレート（Anti-Dependencies）
実装エージェントが省力化のために既存エンジン系クレートへ流れて中間表現の二重確保・メモリ肥大を招くのを防ぐため、以下を **明確に禁止** する：
- **HTML / CSS / レイアウト系の既成エンジン禁止**: `html5ever`, `markup5ever`, `kuchiki`, `cssparser`, `selectors`, `lightningcss`, `taffy`, `stylo`, `servo`, `wry`, `webkit2gtk`（すべて独自 Arena DOM + `Atom(u32)` へゼロコピー直結させるためフルスクラッチ実装する）。
- **重量級 JS / C++ / GUI 依存禁止**: `v8`, `rusty_v8`, `mozjs`, `openssl-sys`, `gtk4`, `qt`, `skia-safe` (C++ Skia), `cef`。

### 4.2 許容される低レイヤ基盤クレート
実装エージェントが新規クレートを追加する際は、以下のルールに従うこと：
1. **不要な default-features を必ず切る**（例: `image` の `default-features = false` で `png`, `jpeg`, `webp`, `gif` のみ有効化、`tokio` は必要な機能のみ）。
2. **Pure Rust・小規模依存を優先する**（例外は極小 C 実装の `rquickjs` / `mimalloc` / `rusqlite` のみ）：
   - アロケータ: `mimalloc`
   - ウィンドウ: `winit`
   - 2D 描画/提示: `softbuffer`, `tiny-skia`
   - テキスト: `cosmic-text`（または `fontdb` + `rustybuzz` + `swash`）
   - SVG / フォント: `resvg`（`svg` 機能、`text` + `system-fonts`）、`wuff`（`=0.2.10`、WOFF2 デコーダ。ADR-0005）
   - ネットワーク: `tokio`, `hyper`, `hyper-util`, `http-body-util`, `rustls`, `tokio-rustls`, `rustls-native-certs`, `webpki-roots`, `url`, `encoding_rs`, `flate2`, `brotli`
   - ストレージ/設定: `rusqlite` (`bundled`), `toml`, `serde`, `serde_json`
   - JS（M5・`browser-js` 隔離）: `rquickjs`（QuickJS-ng、feature `js-engine` でコンパイル時除外可）
   - 画像: `image` (最小フィーチャ)
   - ロギング/エラー: `tracing`, `tracing-subscriber`, `thiserror`
   - OS 補助: `arboard`, `rfd`, `directories`, `smallvec`, `rustc-hash`

---

## 5. CI / CD（継続的インテグレーション・リリース）構成方針

- **CI（`.github/workflows/ci.yml`）**: `push`（`main`）、`pull_request`、`workflow_dispatch` で起動。トップレベル `permissions: contents: read`、`concurrency` で古い実行をキャンセル、`timeout-minutes` を設定。
  - `fmt`: `ubuntu-24.04` で `cargo fmt --all -- --check`
  - `check` matrix: `ubuntu-24.04` / `macos-15` で clippy（all-features、Linux は no-default-features も）、`cargo test --workspace --all-features` / `--no-default-features`、リリースビルド（`--locked`、Linux は `--no-default-features` も）、`./target/release/browser --version` スモーク、Linux でサイズ表示
  - アクションは `actions/checkout@v7`、`dtolnay/rust-toolchain@stable`、`Swatinem/rust-cache@v2` を使用（2026-12 時点のメジャータグ）。
- **リリース（`.github/workflows/release.yml`）**: `v*` タグ push と `workflow_dispatch`（任意の既存 `tag`、`publish` boolean、既定 false）。ネイティブランナー 4 ターゲット:
  - `ubuntu-24.04` → `x86_64-unknown-linux-gnu`
  - `ubuntu-24.04-arm` → `aarch64-unknown-linux-gnu`
  - `macos-15` → `aarch64-apple-darwin`
  - `macos-15-intel` → `x86_64-apple-darwin`
  - 各ビルドで `browser-<version>-<target>.tar.gz`（`browser` + `LICENSE-MIT` + `LICENSE-APACHE`）を作成し、`browser --version` が `Browser <version>` と一致することを確認。リリースジョブ（`permissions: contents: write`、`gh` CLI）が `SHA256SUMS` を生成・検証して GitHub Release を作成/更新。`workflow_dispatch` で `tag` 未指定の場合はアーティファクトのみ生成。
  - アクションは `actions/checkout@v7`、`actions/upload-artifact@v7`、`actions/download-artifact@v8` を使用（2026-12 時点のメジャータグ）。
- **未対応 / 延期**: Windows は Tier 2（将来対応）としてリリース対象外。GUI/Xvfb テストジョブ、ベンチマークジョブは現状なし。テストは外部ネットワーク非依存・ヘッドレスで実行可能であること。

---

## 6. macOS メディア再生（Phase 1, ADR-0009）

- `browser-platform::media` が `cfg(target_os = "macos")` の AVFoundation 統合を閉じ込める。メインスレッド専用の `MediaService` が `AVPlayer`/`AVPlayerItem`/`AVPlayerLayer` を所有し、winit の `NSView` ルートレイヤーに追加したコンテナ `CALayer` に動画レイヤーを配置する。非 macOS では no-op スタブ（`capabilities() == MediaCapabilities::NONE`）を提供する。
- 依存関係（macOS のみ、exact-pin）: `objc2-av-foundation = "=0.3.2"`（`std`, `AVAnimation`, `AVPlayer`, `AVPlayerItem`, `AVPlayerLayer`, `objc2-quartz-core`, `objc2-core-media`, `objc2-core-foundation`）、`objc2-quartz-core = "=0.3.2"`（`std`, `CALayer`, `objc2-core-foundation`）、`objc2-core-media = "=0.3.2"`（`std`, `CMTime`）、`objc2-core-foundation = "=0.3.2"`（`std`, `CFCGTypes`）。既存の `objc2` / `objc2-app-kit` / `objc2-foundation` に必要な feature を追加（`objc2-app-kit`: `objc2-quartz-core`, `NSResponder`, `NSGraphics`、`objc2-foundation`: `NSObject`, `NSString`, `NSURL`, `NSError`, `NSDate`, `NSRunLoop`）。いずれも `Cargo.lock` に既存の objc2 ファミリで、新規の外部クレートは追加していない。
- unsafe ポリシー: `browser-platform` は `#![deny(unsafe_code)]` を維持し、`src/media.rs` の `mod macos` にのみスコープ付き `#[allow(unsafe_code)]` と `SAFETY:` コメントを置く（raw `NSView` 参照は `attach_window` の 1 箇所、残りは AVFoundation/CoreAnimation の unsafe メソッド呼び出し）。`MediaService` は `MainThreadMarker` を保持するため `!Send` で、メインスレッド外からは使用できない。
- 機能: H.264/AAC MP4、HLS（AVFoundation 依存）、MP3 音声の再生、`canPlayType()`、`<video>`/`<audio>` 状態プロパティと主要イベント、Promise ベース `play()`、`poster` 描画、`<source>` 選択、`<video controls>` クリックでの再生/一時停止トグル、スクロール/リサイズ/ナビゲーション/クローズ時のオーバーレイ追従と破棄。
- 非対応: WebM/VP9/AV1/Ogg/Opus、DRM、CSS transform/clip の完全追従、`<audio controls>` UI、子フレーム内メディア。詳細と検証は [ADR-0009](./adr/0009-media-playback.md) と `docs/09` §6.12 を参照。

## 7. macOS MSE（Phase 2b, ADR-0010）

- `browser-engine/src/mse.rs` が `MediaSource`/`SourceBuffer` 状態と fMP4 パーサを所有し、`browser-platform::media::MediaService` が `127.0.0.1:0` のループバック HTTP HLS サーバー経由で AVPlayer に H.264/AAC fMP4 を渡す。muxed 単一 SourceBuffer と別 video+audio SourceBuffer（HLS master）に対応し、任意チャンク分割 append、`endOfStream`、seek、remove、abort、`mode=sequence`、`timestampOffset`、appendWindow を扱う。`MediaSource.isTypeSupported()` は H.264/AAC fMP4 のみ `true`。
- 依存関係（macOS のみ、exact-pin）: 既存の `objc2-av-foundation = "=0.3.2"` に `AVPlayerItemOutput`, `AVPlayerItemTrack`, `AVAssetTrack`, `AVMediaFormat`, `objc2-core-video` を追加し、`objc2-core-video = "=0.3.2"`（`std`, `CVBase`, `CVBuffer`, `CVImageBuffer`, `CVPixelBuffer`, `CVReturn`）を追加、`objc2-foundation` に `NSDictionary`, `NSValue` を追加。いずれも `Cargo.lock` に既存の objc2 ファミリで新規外部クレートなし。
- unsafe は `browser-platform/src/media.rs` の `mod macos` のみ（`AVPlayerItemVideoOutput` 生成、`CVPixelBuffer` ロック/コピー、`AVPlayerItem` 差し替え、`AVAssetTrack.mediaType`）。`SAFETY:` コメントと `MainThreadMarker` 制約を維持する。
- 検証: `browser-engine/tests/mse_tests.rs`（4 テスト）、`browser-common` codec マトリクス、`browser-platform/examples/mse_smoke.rs`（実 AVFoundation + `AVPlayerItemVideoOutput` フレーム画素 + video/audio トラック確認）。詳細は [ADR-0010](./adr/0010-mse-media-source.md) と `docs/09` §6.14。
