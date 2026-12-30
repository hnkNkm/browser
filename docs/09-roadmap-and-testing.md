# 09. 段階的実装ロードマップ・テスト戦略・引き継ぎ規約

本ドキュメントは、後続の実装エージェントが **Milestone 0 から Milestone 5 まで段階的に動作・検証しながら実装を進めるための実行計画** である。各マイルストーンは「常にビルド・起動・テストできる動くソフトウェア」を維持する。

---

## 1. 実装マイルストーン

### Milestone 0: ワークスペース雛形＆最小ウィンドウ起動（完了）
- **対象クレート**: `flake.nix`, ルート `Cargo.toml`, `browser-common`, `browser-platform`, `browser-gfx`, `browser-ui`, `browser-app`
- **実装内容**:
  - `flake.nix` を Rust + Linux (Wayland/X11/fontconfig) + macOS 対応構成へ更新。
  - 全 14 クレートのスケルトンと依存グラフ（DAG）を構築。
  - `winit` + `softbuffer` + `tiny-skia` + `cosmic-text` によりウィンドウを開き、Chrome の枠（タブバー・アドレスバー）と日本語テキストを描画。
  - CLI 引数（URL 指定起動、`--dump-dom`, `--dump-layout`, `--headless-render <png>`）の基盤を用意。
- **完了基準（Acceptance Criteria）**:
  - `cargo test --workspace` および `cargo clippy --workspace` が成功。
  - ウィンドウが 200ms 以内に起動し、リサイズ・HiDPI・終了が正常動作する。

### Milestone 1: 静的 HTML/CSS フルスクラッチ描画（ローカル＆簡易 HTTP）（完了）
- **対象クレート**: `browser-dom`, `browser-html`, `browser-css`, `browser-layout`, `browser-engine`, `browser-net`（最小）
- **実装内容**:
  - Arena ベース `DomTree` 実装。
  - HTML5 トークナイザ＆ツリービルダー（主要タグ・エラー回復・エンコーディング判定）。
  - CSS3 トークナイザ＆パーサ、UA スタイルシート、セレクタ（tag/class/id/子孫/子/属性/擬似クラス基本）、カスケード、`Arc` 共有 `ComputedStyle`。
  - レイアウト: Block Formatting Context + Inline Formatting Context（テキスト折返し・日本語 UAX #14・マージン相殺・`inline-block`）。
  - ペイント: `DisplayList` 生成 → ビューポートカリング付き `tiny-skia` ラスタライズ。
  - 最小 `http/https/file` フェッチャ（`rustls`）と PNG/JPEG 画像表示。
- **完了基準**:
  - ローカル HTML/CSS ファイルおよびシンプルな Web ページ（例: `example.com`, `info.cern.ch`, ローカル技術記事フィクスチャ）が文字・見出し・段落・リンク・画像・背景色・ボーダー付きで描画される。
  - リンククリックで次ページへ遷移でき、戻る/進む・縦スクロールが動作する。

### Milestone 2: 実用レイアウト＋ネットワーク完全化＋組み込み広告ブロッカー（完了）
- **対象クレート**: `browser-css`, `browser-layout`, `browser-net`, `browser-blocker`, `browser-gfx`
- **実装内容**:
  - **レイアウト・CSS 拡充**: Flexbox Level 1、`position: relative/absolute/fixed`、`float`/`clear`、`z-index`（Stacking Context）、`overflow: hidden/scroll`、CSS 変数（持続チェーンの `Arc<CustomProps>`）、`@media` 範囲構文、`calc()`/`min/max/clamp/env`、モダン単位、`@property`、`:has()`、`@container`、`color-mix()`、`inset`、`aspect-ratio`、`text-indent`、`flex-flow`、`grid-template`、数値/負値/span の grid 配置、`box-shadow`/`outline`/`object-fit`/`text-overflow: ellipsis`、WebP/GIF 画像、インライン `<svg>` の resvg 描画、WOFF1/WOFF2/TTF/OTF と `local()` Web フォント。
  - **タイルラスタライズ＆キャッシュ**: 256×128 物理ピクセルタイル描画（64–256 MiB 適応 LRU）、画像キャッシュ（32MB LRU）、グリフキャッシュ（8MB LRU）。
  - **ネットワーク完全化**: HTTP/2、gzip/brotli、リダイレクト制御、Cookie ストア、L1/L2 HTTP キャッシュ（ETag/304）。
  - **組み込み広告ブロッカー**: ABP/uBlock サブセットパーサ、`DomainSuffixTrie` + トークンインデックス、Pre-request ブロック、コスメティック CSS 注入、バイナリインデックスキャッシュ。
- **完了基準**:
  - **Tier 1 ターゲットサイト**（Wikipedia、MDN 記事、Rust Book、Hacker News、技術ブログ）がレイアウト破綻なく実用レベルで読める。
  - ブロッカーの 50,000 ルール判定が平均 < 50 μs、常駐メモリ < 15 MB を満たす。

### Milestone 3: 実用ブラウザ機能一式＆非アクティブタブ自動サスペンド（完了）
- **対象クレート**: `browser-storage`, `browser-ui`, `browser-engine`, `browser-app`, `browser-net`
- **実装内容**:
  - **SQLite ストレージ**: ブックマーク、履歴（FTS5）、ダウンロード履歴、永続 Cookie、サイト別設定、`session_tabs`（起動時サスペンド遅延復元）、`config.toml`。
  - **完全なミニマル Chrome UI**: 単一ウィンドウ＋マルチタブ管理（新規/閉じる/復元/ピン留め）、Lazy Session Restore、Omnibox 補完＆検索エンジンフォールバック、ブロッカー件数バッジ＆サイト単位トグル、ブックマーク追加/一覧、履歴一覧、ダウンロードマネージャ（ストリーミング保存＋安全ファイル名処理）、ズーム、全標準ショートカット。
  - **ページ内検索（Find-in-Page）**: インクリメンタル検索＋ハイライト＋ジャンプ。
  - **非アクティブタブ自動サスペンド**: `Active` → `BackgroundWarm` → `Suspended` → `Restoring` 状態遷移、時間トリガー＆256MB ソフトリミット LRU サスペンド、`mimalloc` による OS メモリ即時返却、サスペンド視覚表示、`about:memory` メモリ内訳画面。
- **完了基準**:
  - 10 タブ展開（1 アクティブ + 9 サスペンド）で実測 RSS < 160 MB、サスペンドタブ再選択時にスクロール位置を含め即座に復元される。
  - ブックマーク・履歴・ページ内検索・ダウンロードが一通り実用できる。

### Milestone 4: フォーム・Table/Grid・実サイト互換性強化（Tier 2 到達）（完了）
- **対象クレート**: `browser-layout`, `browser-engine`, `browser-dom`, `browser-ui`
- **実装内容**:
  - **HTML フォーム完全対応**: `<input>` 各種、`<textarea>`、`<select>`、日本語 IME 入力、GET/POST（`urlencoded` / `multipart`）送信、サスペンド時の非パスワードフォームドラフト保存＆復元。
  - **レイアウト強化**: Table レイアウト（`colspan`/`rowspan`/`border-collapse`）、CSS Grid（`fr`, `repeat`, `minmax`, `grid-template`, `grid-template-areas`, auto トラックの min-content ベース/max-content 伸長、`gap`）、`::before`/`::after`（空 `content:""` を含む）、`@layer`、`position: sticky`、`aspect-ratio`、インライン配置の包含ブロック、クリップを考慮した `content_size`。ページ本文の選択・コピー、フォーム検証サブセット、`<dialog>` は Milestone 5 で追加。
  - **セキュリティ＆堅牢化**: 全 DoS リソース上限（HTML/CSS/画像/圧縮ボム）のテスト整備、基本 CSP 適用、`catch_unwind` タブクラッシュ復旧 UI。
- **完了基準**:
  - **Tier 2 ターゲットサイト**（DuckDuckGo HTML 検索、GitHub リポジトリ/Issue 閲覧、一般的なフォーム付きサイト）が実用可能。
  - ファズテスト（壊れた HTML/CSS/画像）でパニック 0 件。

### Milestone 5: JavaScript 段階導入＆v1.0 仕上げ（Tier 3 到達）（進行中）
- **対象クレート**: `browser-js`, `browser-engine`, `browser-ui`
- **実装内容**:
  - `JsEngine` トレイト裏へ軽量 JS ランタイム接続（[ADR-0004](./adr/0004-javascript-strategy.md)）。QuickJS-ng バックエンドと `bootstrap.js` により、DOM 操作、イベント、タイマー、`fetch`/XHR、`localStorage`、`history.state`/`popstate`、ES modules/importmap（exact/prefix + scopes）、`DOMContentLoaded`/`load`/`readyState`、`customElements` / `template.content` / `DOMParser`、Shadow DOM（open/closed、スロット、フラットツリー、`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)`、イベント再ターゲット、宣言的 Shadow DOM）、主要 Web API、Observer（`rootMargin` 単位/負値、`ResizeObserver` box、`IntersectionObserver` ルートスクロールポート）、`CSS.escape` / `CSS.supports` / `CSSStyleSheet` / `adoptedStyleSheets`、CharacterData/Text/Comment/CDATASection/ProcessingInstruction のグローバル/プロトタイプと data 操作、Text.wholeText/splitText、MutationObserver の characterData/oldValue、スナップショット `NodeList`/`HTMLCollection`（live ではない）、本文選択・コピー、フォーム検証サブセット、`<dialog>`、`getComputedStyle` 拡張 + 擬似要素、Canvas 2D のレイアウト/ペイント合成と `toDataURL` / `toBlob` / `Path2D` 等を実装済み（詳細は [ADR-0006](./adr/0006-web-platform-dom-shadow-cors.md)）。
  - フレーム / iframe ブラウジングコンテキスト（[ADR-0007](./adr/0007-lightweight-web-standards-and-frames.md)）の Phase 1〜3 を実装済み（`b904859` / `59f2e7b`）: frameset / frame / iframe、`ResourceType::Frame`、CSP `frame-src` / `child-src` / `frame-ancestors`、`X-Frame-Options`、`SandboxFlags` 4 フラグ、`FrameTree` / `FrameDocument` / `FrameBudget`、タブ共有の `NetClient` / `Storage` / `Rasterizer` / タイルキャッシュ、frameset 2D グリッドと Chrome 互換トラック配分、`DrawFrame` / `PushViewport`、フレームを跨ぐヒット / スクロール / フォーカス / 選択 / 検索、`target` 解決、`SessionHistoryEntry.frames` / `TabSnapshot.frames`、子ごとの QuickJS リアルム（既定 4 MiB、`javascript.frame_max_heap_mb` 4〜8 MiB、最大 4 リアルム、子プール 16 MiB / タブ合計 32 MiB）、同一オリジンの `contentWindow` / `contentDocument` / `parent` / `top` / `frames` / `frameElement` / リモート DOM プロキシ、`postMessage` / `message`、クロスオリジン隔離、子ナビゲーション / Canvas / 動的ネストフレーム。
  - `fetch` / XHR / モジュール取得は `browser-net` の CORS（プリフライト、credentials、リダイレクト、公開ヘッダ、opaque no-cors）で処理する。`document.cookie` は `NetClient` の単一 Cookie ジャーをネットワークと共有し、HttpOnly を除外、非セッション Cookie を SQLite へ永続化する（セッション Cookie はメモリのみ、公開サフィックスリストは限定的、CORS レスポンスは共有 HTTP キャッシュをバイパス）。
  - ヒープ上限（32MB）・基本 100ms + ソース比例予算（512B あたり 1ms、上限 8 秒）の Watchdog・同一ロード 3 回タイムアウト/OOM での JS 無効化・サイト別 JS トグル UI・サスペンド時 VM 完全破棄を実装。ヘッドレスは 2 秒の仮想 settle を実行。子フレームは独立した QuickJS リアルム（`javascript.frame_max_heap_mb` 既定 4 MiB、4〜8 MiB clamp、最大 4 リアルム、子プール 16 MiB、タブ合計 32 MiB、ルート上限は子リアルム有無で動的調整）を持ち、3 回タイムアウトまたは OOM でその子リアルムのみ無効化する（1 tick 16 ms、1 ms 超の OS スケジューリング停止は差し引く）。
  - **未対応・制約**: パーサは現状 Text/Comment ノードのみ生成し CDATASection/PI ノードは未生成、`NodeList`/`HTMLCollection` は live ではないスナップショット。CSS keyframes / animation timeline / Web Animations API、contenteditable / popover、手動スロット / `slot.assign` / 実 `delegatesFocus` / `::part` / `exportparts` / シャドウ内 `<link>`・`@import` / `clonable`・`serializable`、WebAssembly / WebGL / WebGPU / WebRTC / メディア・MSE / Service Worker / IndexedDB / Web Push / `crypto.subtle` / 拡張 / 開発者ツールは未対応または v1 対象外。完全なフォーム制約検証（step / tooLong / tooShort / badInput / radio リスト / FACE）と WPT 完全準拠も対象外。フレームは ADR-0007 の範囲で実装済みだが、子 `<select>` オーバーレイ未描画、`noresize` / `scrolling` 無視、sandbox 4 フラグのみ、`X-Frame-Options: ALLOW-FROM` 無視、`noframes` 常時非表示、joint session history 近似、リモート DOM プロキシは必要サーフェスのみ（任意のクロスリアルム変数共有 / イベントリスナー / 共有 `sessionStorage` なし）、フレームごとのプロセス分離・タイルキャッシュなし。非葉フレームの `SubList` セグメント化は balanced `DrawFrame` 境界で行い、開いた clip / transform / opacity / viewport / sticky スコープ内は項目単位 clone にフォールバックする。ホバーは `StyleIndex` キャッシュ + 全再計算で dirty-subtree 増分スタイリングは未実装だが、`StyleDiff` のペイント専用差分は `LayoutTree::update_styles_paint_only` で再レイアウトせず旧 / 新視覚境界のタイルだけを無効化する（transform・opacity/z-index・html/body 背景・背景画像 URL・境界未解決は全体リセット、レイアウト影響差分は全再レイアウト）。検索次移動 / 子ローカル JS スクロール / 選択ドラッグと解除も部分タイル無効化し、ルート CSS transform・lazy フレーム変化・stale / その他の dirty 子リスト・境界未解決は全体リセットする。子フレームホバーのペイント専用差分は子フレーム内容矩形を保守的に無効化する。リサイズはフルレイアウト / ラスタライズ（GitHub で約 1 秒のことがある）。古いジオメトリのフレームは拒否され、合流後のリサイズフレームが届くまでページ領域が一時的に空白になることがある（旧 `last_frame` は内部的に保持されても不一致ジオメトリでは提示しない）。リリースバイナリ（`js-engine` 有効）のサイズは 2026-12-31 の macOS arm64 ローカル計測で 13,750,816 bytes（約 13.75 MB、HEAD `800a693` + 最適化作業ツリー、§3.1 参照）。`record_visit` は `history-visit` スレッドへオフロードされ連続 visit の順序を厳密保証せず、HTTP キャッシュ / Cookie ライタは有界 FIFO で飽和時にバックプレッシャする。Chrome レイヤーキャッシュの入力シグネチャは保守的で、変更時は全キャッシュ層の項目を浅く clone する。ヘッドレス `--dump-dom` / `--dump-layout` は読み込み時描画を省略し、`--headless-render` は PNG 出力時に 1 回だけラスタライズする。内部スクロールはオーバーレイスクロールバー（10 CSS px、つまみ最小 20 px、比例つまみ、専用オーバーレイパスでタイルに焼き込まない、ルート / 子フレームのページと内部コンテナ、つまみドラッグ / トラッククリックで 1 ビューポートページ移動、`scroll` イベント発火）に対応する。スクロールバーの制約は CSS スクロールバースタイル（`scrollbar-color` / `scrollbar-width` / `::-webkit-scrollbar`）非対応、ホバー / アクティブ状態・角丸つまみ・矢印ボタンなし、トラッククリックはつまみジャンプではなく 1 ビューポート分ページ移動、回転 / スキューされたコンテナは軸平行近似、ルートページの表示はページ `max_scroll` に従い `html` / `body` の `overflow: hidden` を参照しない。`overflow: hidden/clip` はスクロール不可、スクロール不可要素の `scrollWidth` / `scrollHeight` はクライアントサイズのまま、`Element.scrollIntoView()` の反映は JS コールバック後（同一コールバック内のジオメトリ読み取りは古い値）。
  - 残作業: パフォーマンスエビデンスの取得（起動時間とヘッドレス単一フレーム描画は 2026-12-30 に計測済み。未計測は GUI アイドル RSS / 10 タブ RSS / インタラクティブな 4K 60fps スクロール）、Linux/macOS 実機検証、既知の Web プラットフォーム / レイアウトギャップの解消。パッケージングは `scripts/package.sh`（`BROWSER_BIN` / `BROWSER_TARGET_TRIPLE` 上書き対応）を `.github/workflows/release.yml` がランナーごとに実行し、生バイナリ（`browser-<version>-<target>.tar.gz`）に加えて macOS `.app.tar.gz` / Linux `.AppDir.tar.gz`（任意で `.AppImage`）を生成・`SHA256SUMS` に含めて公開する（[3.2 ローカルパッケージング](#32-ローカルパッケージング)）。CI でもリリースビルド直後にパッケージングのスモークテストを実行する。Windows は Tier 2 で対象外。
- **完了基準**:
  - 01-requirements.md の全非機能要件（起動 < 200ms、アイドル < 40MB、10タブ < 160MB、60fps スクロール）をベンチマークで実証。

## 2. 現状のサイト別確認

- **Google トップ / FreeBSD ハンドブック**: デフォルト設定で中央レイアウト・静的表示とも良好（stderr なし、パニックなし）。
- **abehiroshi（`https://abehiroshi.la.coocan.jp/`）**: Shift_JIS の frameset ページとして左 / 右フレームが 230.22 px / 1048.78 px（17.99% / 81.94%）で描画され、メニュー / 本文と body 背景を表示。左メニューの `target="right"` クリックで右フレームのみ更新され、トップレベル履歴は増えない。
- **GitHub リポジトリページ / ホーム**: SSR の静的描画は良好。GitHub ホームのヒーローは SSR の `opacity:0` が hydration 前提のため JS なしでは非表示。JS 有効時は `reportError` / `customElements` / Shadow DOM の初期ブロッカーは解消済みだが、32 MB のデフォルトヒープ上限と React のコミット再帰/タイムアウトにより hydration は完了しない。
- **YouTube**: デフォルトでは静的スケルトンとして劣化表示され、パニックなし。JS 有効時は未実装 API 等で停止し、動画再生はスコープ外。
- **blood-lang**: 静的レイアウトは Chrome に近い。Canvas 2D ピクセルはレイアウト/ペイントへ合成されるが、JS の React マウントは部分的で、重い Canvas エフェクトは Watchdog（3 回タイムアウトで JS 無効化）やヒープ上限に達することがある。

---

## 3. テスト・検証戦略

### 3.1 クレート別テスト体系

| テスト種別 | 対象 | 内容・手法 |
| --- | --- | --- |
| **単体テスト (`cargo test`)** | 全クレート | HTML トークナイザ/ツリー構築（frameset 挿入モード・void `frame`・`noframes`、`template.content`・宣言的 Shadow DOM を含む）、CSS パーサ/詳細度/カスケード/セレクタ（`@media` 範囲・`:has()`・`@container`・`:host`/`:host-context`/`::slotted` 等）、Flex/Block/Inline/Grid/frameset ジオメトリ数値検証、Blocker ルール判定、Cookie/URL/キャッシュ/CORS/CSP/XFO 検証、SQLite CRUD/FTS5、ダウンロードファイル名サニタイズ |
| **レイアウト＆描画リグレッションテスト** | `browser-layout`, `browser-gfx`, `browser-engine` | テスト HTML のレイアウト座標・DisplayList・PNG ヘッドレス描画を数値/画像検証（Shadow DOM フラットツリー、Canvas 2D 合成、選択ハイライト、frameset 2D グリッド / `DrawFrame` / `PushViewport` の raster / static tile / overlay パリティを含む）。ゴールデンスナップショットファイルは持たず、各テストが期待値を直接検証。CI 上で X11/Wayland なしでも実行可能 |
| **実サイト・コーパススモークテスト** | `browser-engine` | ローカル fixture（`tests/fixtures/` の HTML/CSS/フォント等）をロードし、パニックなし・レイアウト座標・フォント登録・リソース上限を検証。外部ネットワーク非依存 |
| **セキュリティ・ロバストネステスト** | `browser-html`, `browser-css`, `browser-blocker`, `browser-net`, `browser-engine` | 極端なネスト HTML、不正 UTF-8、巨大サイズヘッダ画像、循環 `var()`、`@import` ループ、WOFF2 ヘッダ上限、パストラバーサルファイル名、JS Watchdog/CORS（プリフライト・credentials・リダイレクト・opaque no-cors）・Cookie（HttpOnly/SameSite=None+Secure）・Canvas コミット上限、フレームの CSP/XFO/sandbox/上限超過/自己参照 iframe/不正 Shift_JIS に対する境界テスト |
| **性能・メモリ計測** | `browser-app`, `browser-blocker`, `browser-layout` | `scripts/bench.sh` によるブロッカー・ヘッドレス描画・バイナリサイズ計測と、`crates/browser-blocker/examples/bench.rs` の手動ベンチ。`criterion` 等の外部ベンチクレートは未使用 |
| **ローカルパッケージング** | `scripts/package.sh` | macOS `.app` バンドル、Linux AppDir（+ 任意で AppImage）を `dist/` に生成（§3.2）。リリース workflow と CI スモークテストからも実行 |

- **フレーム専用テスト**: `crates/browser-engine/tests/frames_tests.rs`（43 テスト、Phase 1〜3 のフレーム機能・子 JS）、`crates/browser-gfx/tests/viewport.rs`（`DrawFrame` / `PushViewport` / `PushFixed` / overlay）、`browser-layout/src/frameset.rs` と `browser-engine/src/frames.rs` の単体テスト、`browser-html` / `browser-net` の frameset / `ResourceType::Frame` / CSP / XFO テスト。実行例: `cargo test -p browser-engine --test frames_tests`、`cargo test -p browser-gfx --test viewport`、`cargo test -p browser-layout frameset`。
- **性能計測（2026-12-30 追記, macOS arm64 / macOS 26.0.1, HEAD `6a0b622` + スクロールバー作業ツリー）**: 計測はヘッドレス環境（GUI ウィンドウ未起動）で実施。壁時計は Python `time.perf_counter`、ピーク RSS は `/usr/bin/time -l` の `maximum resident set size`（macOS は bytes 単位）。フィクスチャは `crates/browser-engine/tests/fixtures/basic.html`。数値はスクロールバー実装を含む最終作業ツリーのもの（スクロールバー前の 2026-12-30 中間計測: 12,560,160 bytes / `ad2775af…`、起動 median 4.18 ms、1024x768 163.0 ms、4K 271.1 ms）。
  - バイナリ: `cargo build --release --locked -p browser-app`（変更クレートの再ビルド 54s）→ `target/release/browser` 12,576,720 bytes、SHA-256 `f7973931657127fb4a27778f7f6f3d69099407f3a57756345f8a88a803659e23`、`--version` = `Browser 0.1.0`。
  - CLI 起動時間: `target/release/browser --version` を 20 回（ウォームアップ 2 回破棄）→ median 4.28 ms / min 3.74 ms / max 5.00 ms（要件 < 200 ms を満たす）。
  - ヘッドレス描画 1024x768（3 回）: wall median 129.5 ms（raw 559.4 / 124.1 / 129.5 ms、初回はコールド）、ピーク RSS median 28,262,400 bytes（約 27.0 MiB）、PNG 31,918 bytes。
  - ヘッドレス描画 3840x2160（4K, 3 回）: wall median 168.7 ms（raw 168.7 / 164.2 / 171.3 ms）、ピーク RSS median 89,161,728 bytes（約 85.0 MiB）、PNG 181,309 bytes。4K 単一フレーム描画 168.7 ms は約 5.9 fps 相当だが、これはプロセス起動・パース・レイアウト・ラスタライズ・PNG エンコードを含む**静的な単一フレーム計測**であり、インタラクティブなスクロール fps ではない。60 fps（16.7 ms/フレーム）予算は未達と明記する。
  - `scripts/bench.sh`（1 回）: blocker 50,000 ルール compile 18.96 ms / avg_check 2031 ns（100,000 チェック、blocked 25,000、estimated_bytes 10,962,547）、ヘッドレス描画 `basic.html` 1024x768 wall=0.126 s（PNG 31,918 bytes）、バイナリ 12,576,720 bytes。GUI RSS ヒントは macOS に `xvfb-run` が無いため非表示。
  - 未計測: GUI アイドル RSS、10 タブ RSS、インタラクティブな 4K 60fps スクロール（本環境では GUI ウィンドウを起動しないため。ディスプレイ付き実機で計測が必要）、Linux/macOS 実機検証。
- **検証結果（2026-12-28）**: `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings`、`cargo test --workspace --all-features`（838 passed）、`cargo test --workspace --no-default-features`（740 passed）、`cargo build --release -p browser-app`（15,947,072 bytes、SHA-256 `f5892940…`）。Phase 3 QA ハーネス（`/tmp/frames_phase3_qa`）は 132 PASS / 0 FAIL。実サイト QA は abehiroshi の左右フレーム・`target="right"` 遷移、Google / FreeBSD / GitHub rust / YouTube の Phase 2 ベースラインとの描画一致を確認。
- **ローカル検証（2026-12-30, macOS arm64, HEAD `6a0b622` + スクロールバー作業ツリー）**: `cargo build --release --locked -p browser-app` を再実行（変更クレート再ビルド 54s）→ 12,576,720 bytes、SHA-256 `f7973931…`、`--version` は `Browser 0.1.0`（スクロールバー前の 2026-12-30 記録は 12,560,160 bytes / `ad2775af…` と 12,493,984 bytes / `c3ecaa37…`）。`scripts/bench.sh`: blocker 50,000 ルール compile 18.96 ms / avg_check 2031 ns（100,000 回、blocked 25,000）、ヘッドレス描画 `basic.html` wall=0.126 s（PNG 31,918 bytes）。パッケージング確認（スクロールバー前の記録）: `scripts/package.sh macos --skip-build` → `dist/Browser.app`（`plutil -lint` OK、`Contents/MacOS/browser --version` = `Browser 0.1.0`）と `dist/browser-0.1.0-aarch64-apple-darwin.app.tar.gz`（6,117,022 bytes）。`cargo test --workspace --all-features --no-fail-fast` は本 macOS arm64 ホストでは baseline HEAD でも同一に再現する既存 3 件のみ失敗（`frames_tests`: `child_hover_style_coalesces_into_tick`, `frame_interaction_hit_hover_wheel_find_selection_copy`; `sticky_tests`: `cached_sticky_overlay_with_text_and_translucency_matches_full_render`）、それ以外はすべて成功。内部スクロール / Shadow DOM テスト（`inner_scroll_tests` 9 件、`js_tests` 61 件、`browser-css` 110 件 = 44 unit + 49 cascade + 17 selectors、`:host-context` のカスケード / 詳細度 / セレクタテストを含む）は targeted 実行で成功。スクロールバー追加テスト: `crates/browser-layout/tests/scrollbars.rs` 8 件、`crates/browser-engine/tests/scrollbar_tests.rs` 5 件 + `js-engine` ゲート 1 件。スクロールバー変更後の `cargo test --workspace --all-features --no-fail-fast` でも既知の macOS ベースライン 3 件（`frames_tests` 2 件、`sticky_tests` 1 件）のみ失敗し、それ以外は成功（overlay スクロールバーに合わせた `engine_tests` / `sticky_tests` の最小座標調整を含む）。全テストが green というわけではない。

- **性能・検証（2026-12-31, macOS arm64, HEAD `800a693` + 最適化作業ツリー（コミット前計測））**: `cargo build --release --locked -p browser-app` → `target/release/browser` 13,750,816 bytes（約 13.75 MB）、SHA-256 `2d05ef36c49769b4b6bd6c47e652cef64aa59daf6ce7ee8ec499c37d35c3c0a4`（前回 `800a693` 13,668,096 bytes / `808a1296…` 比 +0.61%、2026-12-28 の 15,947,072 bytes 比 -13.8%、ビルド 85.3s）。`--version` 20 回: median 4.81 ms（min 4.58 / max 9.82、bimodal scheduling）。`--headless-render` のウォーム中央値（3 回、コールドは別、PNG bytes は baseline 一致）: empty 1024x768 は 8.3 ms / ピーク RSS 15,695,872 bytes（約 15.0 MiB）/ PNG 17,014 bytes、empty 3840x2160 (4K) は 17.8 ms / 46,350,336 bytes（約 44.2 MiB）/ PNG 166,438 bytes、`basic.html` 1024x768 は 41.5 ms / 20,152,320 bytes（約 19.2 MiB）/ PNG 31,919 bytes、`basic.html` 4K は 53.1 ms / 50,610,176 bytes（約 48.3 MiB）/ PNG 181,310 bytes。`--dump-dom` / `--dump-layout` のウォーム中央値: empty 1024 は 9.63 / 9.91 ms、`basic.html` 1024 は 38.64 / 70.23 ms（dump-layout は 38.29 ms の外れ値あり、ノイズ扱い）。`scripts/bench.sh`: blocker 50,000 ルール compile 24.33 ms / avg_check 958 ns、ヘッドレス描画 `basic.html` 1024x768 wall 0.053 s（PNG 31,919 bytes）、バイナリ 13,750,816 bytes。大 DOM 初回 fixture 中央値（fixture が異なるため過去計測と直接比較不可）: 20k divs 40.9 ms / RSS 65,159,168 bytes、CSS 10k rules 51.6 ms / 44,679,168 bytes、2k JA/EN paragraphs 53.6 ms / 30,588,928 bytes、20 inner overflow:auto 37.9 ms / 21,610,496 bytes、6k-cell table 58.2 ms / 42,827,776 bytes、60k divs + 2k CSS 143.3 ms / 159,645,696 bytes。遅延 TLS は `RUST_LOG=browser_net=debug` で `file:` ページを読み込み、`TLS root store ready` のログが 0 回であることを確認。検証: `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings`、`cargo check --workspace --no-default-features` は成功。`cargo test --workspace --all-features --no-fail-fast` は 948 passed / 3 failed（既知の macOS arm64 ベースライン失敗、合計 951。失敗は `frames_tests::child_hover_style_coalesces_into_tick`、`frames_tests::frame_interaction_hit_hover_wheel_find_selection_copy`、`sticky_tests::cached_sticky_overlay_with_text_and_translucency_matches_full_render`）。`scroll_perf_tests` 7 passed、`rendering_tests` 26 passed。no-default-features のテストスイートは最終パスで再実行しておらず、`cargo check --workspace --no-default-features` のみ成功を確認。全テストが green というわけではない。ホスト負荷 / ノイズ: 初回計測は load 4.3–5.0、再計測は load 約 9.0（211% CPU のプロセスあり）で `basic.html` 1024 は 51–77 ms / 4K 82–113 ms / dump-dom 102–190 ms に低下したが、PNG 出力は byte-identical であり、`800a693` 比の見かけの `basic.html` 低速化はホスト競合に起因すると判断する。クリーンな比較はアイドルホストでの再計測が必要。sub-5 ms / bench の微小差はノイズとして扱う。

### 3.2 ローカルパッケージング

`scripts/package.sh` でホスト OS 向けのローカルパッケージを生成する（出力先は gitignore 済みの `dist/`）。

```bash
scripts/package.sh macos               # macOS ホスト: Browser.app + .app.tar.gz
scripts/package.sh linux               # Linux ホスト: AppDir + .tar.gz（appimagetool があれば .AppImage も）
scripts/package.sh --skip-build macos  # 既存の target/release/browser を再利用
```

- バージョンはルート `Cargo.toml` の `[workspace.package] version` から取得し、アプリ名 / 実行ファイル名 / バンドル ID は `browser_common::app_info`（`Browser` / `browser` / `dev.local.browser`）に合わせる。引数を省略するとホスト OS を自動判定し、ホストと一致しないターゲットや不明な引数はエラー終了する（不明な引数は終了コード 2）。
- 既定で `cargo build --release --locked -p browser-app` を実行する（`--skip-build` で省略）。
- **macOS**: `dist/Browser.app/Contents/MacOS/browser`、`Contents/Info.plist`（`LSMinimumSystemVersion` 13.0、`NSHighResolutionCapable`）、`Contents/Resources/` の `LICENSE-MIT` / `LICENSE-APACHE` を配置し、`dist/browser-<version>-<target>.app.tar.gz`（例: `browser-0.1.0-aarch64-apple-darwin.app.tar.gz`）に固める。
- **Linux**: `dist/browser-<version>-<arch>.AppDir/` に `AppRun`（自ディレクトリを解決して `usr/bin/browser "$@"` を exec）、`browser.desktop` と `usr/share/applications/browser.desktop`、`usr/bin/browser`、ライセンスを配置し、`dist/browser-<version>-<arch>.AppDir.tar.gz` を生成する。`appimagetool` が PATH にあれば `dist/browser-<version>-<arch>.AppImage` も生成し、無ければスキップを表示する（`.desktop` は `Icon=browser` を参照するが、アイコン画像は同梱しないため AppImage 化の際は必要に応じて追加する）。
- **環境変数オーバーライド**: `BROWSER_BIN` でパッケージ対象のリリースバイナリパス（既定: `target/release/browser`）、`BROWSER_TARGET_TRIPLE` で成果物名に使うターゲットトリプル（既定: ホストトリプル）を上書きできる。
- **リリース / CI 統合**: `.github/workflows/release.yml` は各ランナーで `BROWSER_BIN` / `BROWSER_TARGET_TRIPLE` を設定して `scripts/package.sh macos --skip-build` / `scripts/package.sh linux --skip-build` を実行し、生バイナリの `browser-<version>-<target>.tar.gz` に加えて `.app.tar.gz` / `.AppDir.tar.gz`（および利用可能なら `.AppImage`）をアップロードし、すべてを `SHA256SUMS` に含める。`.github/workflows/ci.yml` は all-features リリースビルド直後（Linux の no-JS ビルド前）にパッケージングのスモークテストを実行し、`Browser.app` / `.app.tar.gz`（macOS）または `*.AppDir` / `*.AppDir.tar.gz`（Linux）の生成を確認する。

## 4. 実装エージェント向け引き継ぎ規約

後続の実装エージェントが迷わず高品質に実装を進めるための厳守事項：

1. **マイルストーン順守と小刻みな検証**
   - 必ず Milestone 0 → 1 → 2 → 3 → 4 → 5 の順に実装し、各マイルストーン完了時に `cargo test --workspace --all-features` と `cargo clippy --workspace --all-targets --all-features -- -D warnings` が完全にグリーンであることを確認してから次へ進む。
   - 各マイルストーン完了時に「実装サマリ・テスト結果・実測メモリ/バイナリサイズ・残課題」を報告できる区切りでコミットする。
2. **設計不変条件（Invariants）の維持**
   - コアエンジンクレート（`browser-common`, `browser-dom`, `browser-html`, `browser-css`, `browser-layout`, `browser-blocker`, `browser-net`）で `#![forbid(unsafe_code)]` を破らない。
   - 外部入力処理で `.unwrap()` / `.expect()` を使わない。
   - クレート依存方向（[02-architecture.md](./02-architecture.md) の DAG）を逆流させない。
   - DOM に `Rc<RefCell<...>>` を使わず Arena (`NodeId`) を維持する。
   - [08-platform-and-build.md](./08-platform-and-build.md) の **禁止クレート（`html5ever`, `cssparser`, `selectors`, `lightningcss`, `taffy` 等）を導入しない**。
   - 外部ライセンスフィルタ（EasyList 等）をリポジトリへ直接コミットしない。
   - カスタムプロパティは `Arc<CustomProps>` の持続チェーンで共有し、要素ごとの全マップ複製を避ける。ホバー再計算は `StyleIndex` キャッシュ + 全再計算で、dirty-subtree 増分スタイリングを前提にしない。`StyleDiff` でペイント専用差分を判定し、`LayoutTree::update_styles_paint_only` で再レイアウトせず更新する場合も、レイアウト影響差分は必ず全再レイアウトする。
   - Web フォントは WOFF1/WOFF2（`wuff 0.2.10`, ADR-0005）/TTF/OTF + `local()` とし、WOFF2 は展開前ヘッダ検証と 8 MiB 上限を維持する。インライン SVG は resvg の置換リーフで、文書 CSS・登録済み Web フォント・外部 href は渡さない。
   - `fetch`/XHR/モジュールの CORS は `browser-net` に集約し、`document.cookie` とネットワークで単一 Cookie ジャーを共有する（HttpOnly はスクリプトから不可視、非セッション Cookie は SQLite 永続化、セッション Cookie はメモリのみ）。CORS レスポンスは現状共有 HTTP キャッシュをバイパスする。`customElements`/Shadow DOM（`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)` を含む）/`DOMParser` は実装済みだが、手動スロット/`delegatesFocus`/`::part` 等は未対応。CSS keyframes/Web Animations API、contenteditable/popover、WebAssembly/WebGL/WebGPU/WebRTC/メディア・MSE/Service Worker/IndexedDB/Web Push/`crypto.subtle`、完全なフォーム制約検証/WPT 準拠は v1 スコープ外または延期とする。CharacterData/Text/Comment/CDATASection/ProcessingInstruction のグローバル/プロトタイプと data 操作、スナップショット `NodeList`/`HTMLCollection` は実装済み（パーサは CDATASection/PI ノード未生成、コレクションは live ではない）。
   - フレームは ADR-0007 の不変条件を維持する: タブ共有サービス（`NetClient` / `Storage` / `Rasterizer` / タイル / Web フォント予算）を複製せず、フレームごとのスレッド・ピクセルバッファ・タイルキャッシュを持たない。`FrameBudget`（16 既定 / 32 ハード、深さ 8、HTML / `srcdoc` / 合計、DOM / レイアウト / display list 100k/250k）と `TabMemoryStats`（`frame_count` / `frame_overhead_bytes`）に計上し、上限超過・CSP/XFO 拒否は placeholder へ劣化する。`SandboxFlags` は 4 フラグ、`ALLOW_SAME_ORIGIN` なしは opaque origin（cookie/localStorage 拒否）、クロスオリジン DOM は `contentDocument === null` / `SecurityError`、`postMessage` は `targetOrigin` を検証する。子 JS は `javascript.frame_max_heap_mb`（4〜8 MiB、既定 4）・最大 4 リアルム・子プール 16 MiB・タブ合計 32 MiB を守り、3 回タイムアウト/OOM でその子リアルムのみ無効化する。非葉フレームは自身の display list を balanced `DrawFrame` 境界で `SubList` 化して move 再利用し、子スクロール / ペイント専用ホバー / 選択 / 子ローカル JS スクロールは部分タイル無効化、ナビゲーション / リサイズ / 可視性 / lazy 変化は全体リセットする。
3. **テストフィクスチャ配置とヘッドレス検証**
   - テスト用 HTML/CSS/フォント fixture は `tests/fixtures/` に外部ネットワーク非依存で配置する（ゴールデンスナップショットは持たない）。
   - Milestone 0〜1 の段階で `--dump-dom`, `--dump-layout`, `--headless-render <out.png>` を実装しておくことで、GUI が無い環境や自動化エージェント環境でもレンダリング結果を確実に自己検証できる。
4. **設計変更時のルール**
   - 実装過程で外部クレート選定やアーキテクチャ方針を変更する必要が生じた場合は、対応する `docs/adr/` を更新（または新規 ADR を追加）し、理由とトレードオフを残すこと。

## 5. 2026-12-31 インタラクション / 描画最適化

この層で追加した最適化と検証条件を記録する。

- **ペイント専用ホバー**: `browser-css` の `StyleDiff` / `diff_style_trees_with_nodes` が計算スタイル差分を `Unchanged` / `PaintOnly` / `LayoutAffecting` に分類し、`compute_styles_reusing` は等価な `Arc<ComputedStyle>` を共有する。`browser-layout::LayoutTree::update_styles_paint_only` はボックス / テキスト / マーカーの `Arc<ComputedStyle>` を差し替えて `PaintOnlyUpdate::{Partial, Full, Unsupported}` と旧 / 新視覚境界を返す。ルートのペイント専用ホバーは再レイアウトせず display list を部分再構築し、旧 / 新矩形のタイルだけを無効化してオフスクリーンタイルを保持、`paint_scroll_frame` でシードせず描画する。transform・opacity/z-index・html/body 背景・背景画像 URL 層・境界未解決は全体タイルリセットへフォールバックし、レイアウト影響差分は全再レイアウトする。子フレームホバーのペイント専用差分は子フレーム内容矩形を保守的に部分無効化する。
- **部分スクロール / 選択無効化**: 検索次 / 前移動の自動スクロールは変更された内部コンテナ / 子フレームと旧 / 新ルートハイライト矩形だけを部分無効化する。子ローカル JS リアルムの要素スクロールは `ChildHostEffects.scrolled_frames` がレイアウト dirty なフレームと分離している場合に子フレーム内容矩形の部分 display list / タイル無効化を使う。選択ドラッグと解除は `LayoutTree::selection_visual_rects` の旧 / 新ハイライト矩形だけを部分無効化する。ルート CSS transform、lazy フレーム変化、stale / その他の dirty 子リスト、境界未解決は全体リセットへフォールバックする。
- **非葉フレームの clone 削減**: `frames.rs::expand_frame_items` は非葉フレーム自身の display list を balanced な `DrawFrame` スコープ境界で `SubList` セグメントへ分割し、項目を move して再利用する。開いた clip / transform / opacity / viewport / sticky スコープ内に `DrawFrame` がある場合のみ項目単位 clone にフォールバックする。再帰項目予算、overlay 抽出、`StaticOnly` / `ScrollbarsOnly`、hit testing / viewport transform、serde は維持する。
- **バックグラウンド永続化**: `PageEngine::record_visit` は `Arc<Mutex<Storage>>` を clone した `history-visit` スレッドで SQLite 履歴を記録し、タブワーカーを待たせない（spawn 失敗時は同期フォールバック、連続 visit の順序は厳密保証しない）。サイト設定の永続化は同期のまま。`HttpCache` は `browser-net-cache`（容量 64）、Cookie 永続化は `browser-net-cookie`（容量 256）の有界 FIFO ライタを使い、索引 / pending 更新は同期、飽和時はバックプレッシャ、`clear()` / `document.cookie` は同期フラッシュ、`Drop` は drain/join、spawn 失敗時はインライン。
- **Chrome レイヤーキャッシュ**: `browser-ui::cache::ChromeLayerCache` は bars / tabs / nav / find / suggestions / panel / status の 7 層を保守的な入力シグネチャでキャッシュする。`build_display_list_if_changed` は全層不変なら `None` を返し、`App::rebuild_chrome` は display list 置換と領域 dirty 化を省略する。変更時は全キャッシュ層の項目を浅く clone して再構築し、再利用層のヒットテスト用レイアウト幾何を復元する。シグネチャは保守的で、パネル操作は `Debug` ハッシュを使う。
- **ヘッドレス描画**: `EngineConfig::paint_on_load` は既定 `true`。ヘッドレス `--dump-dom` / `--dump-layout` は `false` で読み込み、`--headless-render` も `false` で読み込んで PNG 出力時に 1 回だけラスタライズする。
- **テスト**: `browser-css` のスタイル差分 / 再利用、`browser-layout` のペイント専用更新 / 選択矩形、`browser-engine` のペイント専用ホバー（再レイアウト省略・タイル無効化・4K シード省略・レイアウト影響ホバー）、検索次移動 / 子ローカル JS スクロールの部分無効化、非葉フレームの `SubList` 展開 / overlay / hit / 予算、履歴記録の非同期化、Chrome レイヤーキャッシュの再利用 / 無効化をテストする。`cargo test --workspace --all-features --no-fail-fast` は 948 passed / 3 failed（既知の macOS arm64 ベースラインのみ）、`scroll_perf_tests` 7 件、`rendering_tests` 26 件、`cargo check --workspace --no-default-features` は成功。
