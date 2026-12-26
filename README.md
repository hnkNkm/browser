# Browser

Rust でフルスクラッチ実装する軽量・省メモリなデスクトップ Web ブラウザです。単一バイナリ `browser` として、HTML / CSS / レイアウト / ペイントのエンジンをワークスペース内の独立クレートで構築し、`winit` + `softbuffer` + `tiny-skia` による CPU 描画で動作します。Linux と macOS を Tier 1（Wayland 優先・X11 フォールバック）、Windows は将来対応（Tier 2）としています。

設計仕様は日本語の [docs/](docs/README.md) にあり、実装上の規範ドキュメントとして扱います。本 README は利用者・コントリビュータ向けの入口であり、AI アシスタント向けの詳細な規約は [AGENTS.md](AGENTS.md) を参照してください。

## 特徴

- **省メモリファースト**: Arena ベース DOM（`Vec<Node>` + `NodeId(u32)`）と `Arc` 共有の `ComputedStyle` を採用。非アクティブタブは `BackgroundWarm` を経て `Suspended` になり、スナップショットだけを残してエンジンを解放します（ピン留めタブは除外）。画像キャッシュ・グリフキャッシュ・HTTP キャッシュには上限を設けています。
- **フルスクラッチ・モジュラーエンジン**: HTML トークナイザ / ツリービルダー、CSS パーサ・セレクタ・カスケード、レイアウト、DisplayList、ラスタライザを Rust クレートとして自作しています。外部依存はプラットフォーム・ネットワーク・画像デコード・フォントシェーピングなどの基盤に限定し、禁止クレートの方針を [ADR-0001](docs/adr/0001-full-scratch-rust-engine.md) で定めています。
- **通信前ブロッカー**: 広告・トラッカーブロッカーをリクエスト送信前（DNS / TLS 確立前）に評価し、不要な通信とパース・描画を遮断します。組み込みルールに加え、ホスト単位の許可リストとコスメティックルールに対応します。
- **No-JS ファースト + 任意の QuickJS**: JavaScript なしでも静的 HTML / CSS とフォームを閲覧できることを基本とし、`JsEngine` トレイト越しに QuickJS-ng（`rquickjs`）をオプションで組み込みます。`browser-app` のデフォルト機能 `js-engine` は有効ですが、実行ポリシーのデフォルトはサイト単位の許可制（`allowlist`）です。
- **安全性と予測可能な劣化**: コアクレートは `#![forbid(unsafe_code)]` を原則とし、壊れた HTML / CSS や未対応機能でもパニックせずフォールバック表示を維持します。タブワーカー境界の `catch_unwind` により、特定タブのクラッシュをタブ単位のエラー画面に隔離します。
- **CPU レンダリング**: `winit` でウィンドウと入力、`softbuffer` でフレーム提示、`tiny-skia` と `cosmic-text` でラスタライズとテキスト描画を行います。スクロールはコンテンツ固定のタイルキャッシュで差分描画し、Chrome はキャッシュした領域から `softbuffer` の `u32` バッファへ直接合成します。

## 現在の実装範囲

開発は継続中です。本ブラウザは一般的な Web サイトとの完全な互換性や本番利用を約束するものではなく、未実装の Web 機能に遭遇した場合は読みやすい表示へ劣化することを前提としています。

現時点で確認できる実装は次のとおりです。

| 領域 | 実装済みの内容 |
| --- | --- |
| アプリ / GUI | 単一ウィンドウ・複数タブ（新規 / 閉じる / 閉じたタブの Undo / ピン留め（左端のピン領域へ移動）/ ドラッグ並べ替え（ピン留め / 通常の領域内）/ 切替）、タブのサスペンドと復元、セッションの遅延復元（スクロール位置・履歴・フォーム下書き・ズームを含むライブスナップショット）、オムニボックス（URL・ローカルファイル・検索クエリ、ブックマーク / 履歴候補）、ページ内検索（ナビゲーション後に状態を再計算）、ズーム（0.25x–5.0x）、戻る / 進む / 再読み込み / 停止（進行中の取得を即時キャンセルし直前のページを維持）、ステータス表示（ホバー URL を離脱時にクリア）、テーマ切替（system / light / dark）、IME 入力を含むテキスト入力（オムニボックス / 検索欄への Ctrl+V ペースト対応） |
| ブラウザ機能 | ブックマーク、閲覧履歴（`file:` の閲覧も記録）、ダウンロード管理（進捗表示・キャンセル・ファイルを開く / フォルダ表示、`Content-Disposition: attachment` によるナビゲーション時の自動ダウンロード）、サイト単位のブロッカー許可リストと JS トグル（`file:` ページの JS トグルに対応）、内部ページ（`about:blank` / `about:newtab` / `about:settings` / `about:memory`）。失敗したナビゲーションはエラーページをセッション履歴に追加し、履歴 / インデックスとセキュリティバッジを更新します |
| レンダリング | HTML パース（エラー回復・`<noscript>` 対応）、Arena DOM、CSS パース / セレクタ / カスケード（`@media`・`@supports`・`@layer`・`@import`・`var()`・`calc()`）、Block / Inline / Inline-Block / Float / 位置指定 / Flexbox / Table / 基本 Grid レイアウト、CJK 改行、DisplayList 生成とタイルラスタライズ、スクロール用のコンテンツ固定タイルキャッシュ（256×128 物理ピクセル、32 MiB LRU 上限）と Chrome オーバーレイ領域キャッシュ、softbuffer の `u32` バッファへの直接合成、矩形クリップのシザー / 有界マスク、有界のテキストシェーピング / スケール画像キャッシュ、PNG / JPEG / WebP / GIF 画像と SVG（`browser-gfx` の `svg` 機能はデフォルト有効） |
| フォーム / 操作 | リンク遷移と新規タブオープン（Ctrl / 中クリック、`file:` / `about:` への制限付き）、同一ドキュメント内のフラグメントリンクスクロール、スクロール、ヒットテスト、`<input>` 各種（`type="file"` のネイティブファイルピッカーと multipart ファイルパート送信を含む）・`<textarea>`・`<select>`・`<button>`、GET / POST（`application/x-www-form-urlencoded` / `multipart/form-data`）、サスペンド時のフォーム入力ドラフト保存、空白クリックによる入力フォーカス解除 |
| ネットワーク | `http` / `https` / `file` / `about` / `data` の読み込み、`hyper` + `rustls`（HTTP/1.1・HTTP/2、gzip / brotli 展開、リダイレクト制限）、HTTPS-First、メモリ / ディスク HTTP キャッシュ、Cookie ストア、CSP のパースと適用、ストリーミングダウンロード |
| ストレージ | SQLite（ブックマーク、FTS5 履歴、ダウンロード、Cookie、サイト設定、セッションタブ）と `config.toml` の読み書き・検証 |
| JavaScript（任意） | `JsEngine` 抽象と `NoopJsEngine`、`js-engine` 機能で QuickJS-ng バックエンド。DOM 参照 / 操作、イベント、タイマー、`fetch`、`localStorage` / `sessionStorage`、`location` / `history`、`console` を提供。web ページから `file:` / `about:` への JS ナビゲーションは拒否し、`history.pushState` / `replaceState` は同一オリジンのみ許可します |
| ヘッドレス CLI | `--dump-dom`、`--dump-layout`（JSON）、`--headless-render <OUT.png>`、`--window-size`、`--zoom`、`--version`、`--help`。ウィンドウやディスプレイなしで動作。存在しないパス風の入力は Web 検索にフォールバックせず明示エラーを返します |

未対応・スコープ外の代表例: 複数ウィンドウ、WebGL / WebGPU、音声・動画のフルメディアパイプライン、ブラウザ拡張 API、Service Worker / WebAssembly / IndexedDB、開発者ツール、ページ本文のテキスト選択・コピー、Web フォント（`@font-face` はパースのみ）、Windows ネイティブ対応。詳細は [docs/01-requirements.md](docs/01-requirements.md) を参照してください。

## 既知の制約

- **WSLg の Wayland バックエンド**: WSLg の RAIL シェルは、Windows ホスト側のウィンドウリサイズや `MoveWindow` に応じた Wayland `configure` イベントを配送しません。この制約は WSLg 側の外部要因です。ブラウザは合成器が返す 0x0 の最大化 `configure` をモニタサイズから補正しますが、ホスト側リサイズの不具合は修正できません。WSLg の Wayland でリサイズ / 最大化が正しく動作しない場合は、X11 で実行してください:

  ```bash
  env -u WAYLAND_DISPLAY DISPLAY=:0 ./target/release/browser https://example.com
  ```

## クイックスタート

### 前提環境

- **Rust**: 1.85 以上（edition 2024）
- **C コンパイラ**: `rusqlite`（bundled）、`mimalloc`、任意の `rquickjs` のビルドに必要
- **Linux**: Wayland または X11、`pkg-config`、`libxkbcommon`、X11 系ライブラリ、`fontconfig`、`freetype`
- **macOS**: AppKit / CoreText などのシステムフレームワーク（`winit` のイベントループはメインスレッドで実行）
- **Nix（推奨）**: `flake.nix` は開発シェル（devShell）のみを提供します。パッケージ出力はありません。`direnv allow` または `nix develop` で Rust・`cargo-nextest`・ネイティブライブラリを揃えられます。

### ビルドと GUI 実行

```bash
cargo build -p browser-app            # target/debug/browser
cargo run -p browser-app -- https://example.com
cargo build --release -p browser-app  # target/release/browser
```

GUI 実行には Wayland / X11（または Xvfb）や macOS のディスプレイが必要です。引数には URL、ローカル HTML ファイルのパス、検索クエリを指定できます。

### ヘッドレス実行

```bash
# DOM を標準出力へ
cargo run -p browser-app -- --dump-dom https://example.com

# レイアウトツリーを JSON で標準出力へ
cargo run -p browser-app -- --dump-layout https://example.com

# ページを PNG にレンダリング
cargo run -p browser-app -- --headless-render out.png --window-size 1024x768 file.html

# ズーム倍率を指定（ヘッドレス / GUI 共通）
cargo run -p browser-app -- --headless-render out.png --zoom 1.5 https://example.com
```

ヘッドレスモードはウィンドウを初期化せず、ディスク HTTP キャッシュを無効にして実行します。存在しないパス風の入力（絶対パス、`./`、`../`、`~/`、ドライブレター付きパスなど）は Web 検索へフォールバックせずエラーを返し、自由文の入力は従来どおり検索クエリとして扱います。

### JavaScript なしのビルド

```bash
cargo build -p browser-app --no-default-features
cargo run -p browser-app --no-default-features -- https://example.com
```

`browser-app` のデフォルト機能 `js-engine` を外すと QuickJS ランタイムをバイナリから完全に除外できます（スクリプトはパースされますが実行されません）。なお `--no-default-features` で無効になるのは JS のみで、`browser-gfx` の SVG サポートは依存クレートのデフォルト機能を通じて有効のままです。

## アーキテクチャ

詳細な設計は [docs/02-architecture.md](docs/02-architecture.md) を参照してください。

- **厳格なクレート DAG**: `browser-common` を最下層とし、純粋クレート（`browser-dom`、`browser-html`、`browser-css`、`browser-layout`、`browser-blocker`）は OS・ネットワーク・ウィンドウに依存しません。その上に `browser-platform` / `browser-storage`、`browser-net` / `browser-gfx` / `browser-js`、`browser-engine` / `browser-ui`、`browser-app` が続きます。依存方向は逆流させません。
- **タブごとのワーカー**: UI スレッド（`winit` + Chrome UI）は `UiToEngine` / `EngineToUi` の mpsc チャネルで、タブごとの `PageEngine` を所有する OS スレッド（`tab-engine-{id}`）と通信します。`PageEngine` は `!Send`（QuickJS を保持）です。
- **描画パイプライン**: フェッチ（ブロッカー → キャッシュ / Cookie → HTTPS-First → `hyper` / `rustls` → 展開）→ HTML パース → CSS カスケード → レイアウト → DisplayList → ラスタライズ → `EngineToUi::FrameReady` → UI スレッドでページとキャッシュ済み Chrome 領域を `softbuffer` の `u32` バッファへ直接合成して提示します。スクロール時はコンテンツ固定タイルキャッシュから差分を組み立てます。ヘッドレス CLI はウィンドウ処理をバイパスします。
- **タブライフサイクル**: `Active` → `BackgroundWarm`（10 秒）→ `Suspended`（300 秒、または 256MB ソフトリミットの LRU）。サスペンド時はページをスナップショットしてエンジンを破棄し、再選択時に復元します。起動時に即ロードするのはアクティブタブのみです。

```mermaid
flowchart LR
    UI["UI スレッド<br/>(browser-app / browser-ui)"] <-->|"UiToEngine / EngineToUi"| Engine["タブワーカー<br/>(browser-engine: PageEngine)"]
    Engine --> Net["browser-net<br/>blocker → cache/cookies → hyper + rustls"]
    Engine --> Pipeline["HTML → CSS cascade → Layout<br/>→ DisplayList → Rasterize"]
    Pipeline -->|"FrameReady"| UI
    UI -->|"compose_into_u32 + softbuffer"| Screen["画面表示"]
```

## ディレクトリ構成

| パス | 内容 |
| --- | --- |
| `crates/browser-common/` | 共有型、ID、幾何、入力、IPC、エラー、セッション、セキュリティ、メモリ |
| `crates/browser-platform/` | OS 固有処理（ディレクトリ、クリップボード、ファイルダイアログ、テーマ、メモリ計測） |
| `crates/browser-dom/` / `browser-html/` / `browser-css/` / `browser-layout/` | Arena DOM、HTML パーサ、CSS パーサ / カスケード、レイアウトエンジン |
| `crates/browser-blocker/` | フィルタパーサ、URL マッチャ、コスメティックルール、組み込みルール |
| `crates/browser-net/` | HTTP / TLS、キャッシュ、Cookie、CSP、ダウンロード、`file:` / `about:` / `data:` |
| `crates/browser-gfx/` | DisplayList、ラスタライザ、テキスト、画像デコード / キャッシュ |
| `crates/browser-js/` | `JsEngine` 抽象と任意の QuickJS 実装 |
| `crates/browser-storage/` | SQLite 永続化と `config.toml` |
| `crates/browser-engine/` | タブ単位の `PageEngine`、ワーカー、フォーム、ヘッドレスヘルパー |
| `crates/browser-ui/` | `winit` 非依存の Chrome UI（タブバー、オムニボックス、検索バー、パネル） |
| `crates/browser-app/` | バイナリ `browser`、ウィンドウループ、タブ管理、合成、CLI |
| `docs/` | 日本語の規範仕様 `01`–`09` と `adr/` |
| `scripts/bench.sh` | ブロッカー・ヘッドレス描画・バイナリサイズの簡易ベンチマーク |
| `.github/workflows/ci.yml` | Linux / macOS でのフォーマット、clippy、テスト、リリースビルド |

## 開発

CI（`.github/workflows/ci.yml`）と同じ検証コマンドです。

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo build --release -p browser-app
cargo build --release -p browser-app --no-default-features
scripts/bench.sh
```

補助的な実行例:

```bash
cargo test -p browser-layout
cargo test -p browser-engine --test engine_tests
cargo test -p browser-engine --features js-engine --test js_tests
cargo test --workspace --no-default-features
cargo doc --workspace --no-deps --open
```

- テストは外部ネットワークに依存せず、ヘッドレスで実行できるよう設計されています。
- `scripts/bench.sh` は `BENCH_FIXTURE=<path>` でヘッドレス描画の入力 HTML を変更できます。
- Nix devShell には `cargo-nextest` も含まれますが、CI は `cargo test` を使用します。
- 実装上の不変条件（DAG、禁止クレート、エラー処理、セキュリティ等）は [AGENTS.md](AGENTS.md) と各設計書に従ってください。

## ドキュメント

- [docs/README.md](docs/README.md) — 設計ドキュメントの目次と設計原則
- [docs/01-requirements.md](docs/01-requirements.md) — 要件定義、対象 OS、非機能目標、スコープ外
- [docs/02-architecture.md](docs/02-architecture.md) — 全体アーキテクチャ、クレート DAG、スレッドモデル、IPC
- [docs/03-rendering-engine.md](docs/03-rendering-engine.md) — HTML / DOM / CSS / Layout / 描画エンジン詳細
- [docs/04-network-and-blocker.md](docs/04-network-and-blocker.md) — ネットワーク層、ブロッカー、ダウンロード
- [docs/05-js-and-interactivity.md](docs/05-js-and-interactivity.md) — イベント、フォーム、JavaScript 段階導入
- [docs/06-ui-and-tab-lifecycle.md](docs/06-ui-and-tab-lifecycle.md) — Chrome UI、ショートカット、タブサスペンド
- [docs/07-storage-and-security.md](docs/07-storage-and-security.md) — SQLite スキーマ、設定、セキュリティ / プライバシー
- [docs/08-platform-and-build.md](docs/08-platform-and-build.md) — プラットフォーム抽象化、ビルド、依存方針
- [docs/09-roadmap-and-testing.md](docs/09-roadmap-and-testing.md) — マイルストーン、テスト戦略、ベンチマーク
- [ADR-0001](docs/adr/0001-full-scratch-rust-engine.md) / [ADR-0002](docs/adr/0002-arena-dom-and-tab-suspend.md) / [ADR-0003](docs/adr/0003-rendering-backend.md) / [ADR-0004](docs/adr/0004-javascript-strategy.md) — アーキテクチャ決定記録
- [AGENTS.md](AGENTS.md) — AI コーディングアシスタント向けの実装ガイド

## ライセンス

本プロジェクトは `MIT OR Apache-2.0` のデュアルライセンスです（`Cargo.toml` の `workspace.package.license` に準拠）。
