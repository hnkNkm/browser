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
  - **未対応・制約**: パーサは現状 Text/Comment ノードのみ生成し CDATASection/PI ノードは未生成、`NodeList`/`HTMLCollection` は live ではないスナップショット。CSS keyframes / animation timeline / Web Animations API、contenteditable / popover、手動スロット / `slot.assign` / 実 `delegatesFocus` / `::part` / `exportparts` / シャドウ内 `<link>`・`@import` / `clonable`・`serializable`、WebAssembly / WebGL / WebGPU / WebRTC / メディア・MSE / Service Worker / IndexedDB / Web Push / `crypto.subtle` / 拡張 / 開発者ツールは未対応または v1 対象外。完全なフォーム制約検証（step / tooLong / tooShort / badInput / radio リスト / FACE）と WPT 完全準拠も対象外。フレームは ADR-0007 の範囲で実装済みだが、子 `<select>` オーバーレイ未描画、`noresize` / `scrolling` 無視、sandbox 4 フラグのみ、`X-Frame-Options: ALLOW-FROM` 無視、`noframes` 常時非表示、joint session history 近似、リモート DOM プロキシは必要サーフェスのみ（任意のクロスリアルム変数共有 / イベントリスナー / 共有 `sessionStorage` なし）、フレームごとのプロセス分離・タイルキャッシュなし。非葉フレームの `SubList` セグメント化は全 `DrawFrame` で行い、各セグメントと `DrawFrame` を開いている clip / transform / opacity / viewport / sticky / fixed マーカーの balanced なコピーでラップする（正確な出力項目数見積り、最大深さ 1024、展開上限 `min(256 * len + 16_384, 1_000_000)`、リスト末尾の未閉スコープは末尾で閉じる（描画結果不変）、深さ 0 の余剰 pop は balanced 区間間の verbatim バリア、種類不一致のスコープのみ項目単位 clone にフォールバック）。ホバーは `StyleIndex` キャッシュ + 全再計算で dirty-subtree 増分スタイリングは未実装だが、`StyleDiff` のペイント専用差分は `LayoutTree::update_styles_paint_only` で再レイアウトせず旧 / 新視覚境界のタイルだけを無効化する（opacity/z-index は変換付きサブツリー境界、transform は祖先/自身の変換行列で旧/新サブツリー境界を計算して部分無効化、背景画像 URL はロード済み画像を再解決して再レイアウトなしで表示し未ロードの hover 専用 URL は取得しない。変更 html/body キャンバス・非平行移動 transform とクリップ脱出スクロール補償の併用・不正ジオメトリ・65,536 box/2048 depth 上限・境界未解決は全体リセット。sticky/fixed 変換と回転/スキューされたクリップ脱出絶対配置は `box_visual_matrix` が解決し、`subtree_visual_bounds` は sticky/fixed 子孫で打ち切らない。レイアウト影響差分は全再レイアウト）。検索次移動 / 子ローカル JS スクロール / 選択ドラッグと解除も部分タイル無効化し、子ローカル JS スクロールはルート CSS transform 下でもフレーム矩形を変換写像して部分無効化する。子ホバー/選択は入れ子フレーム content matrix・祖先/ルート transform・子ビューポートクリップを通して写像する（`map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決、クリップ外の子矩形は `Rect::ZERO` でタイル保持しつつ display list を再構築してオーバーレイキャッシュを破棄、`apply_rect_composition`/`apply_child_rect_composition` がルート矩形 + 子変更を合流）。子ナビゲーション/ロード、lazy ロード/trim、JS/ルート DOM 変更、ルートフォーカス変更、未解決ジオメトリ、`repaint_composed` フォールバック、非表示タブのフォーカス要求、非可逆/未解決 transform、欠落ジオメトリは全体リセットする。リサイズはフルレイアウト / ラスタライズ（GitHub で約 1 秒のことがある）。古いジオメトリのフレームは拒否され、合流後のリサイズフレームが届くまでページ領域が一時的に空白になることがある（旧 `last_frame` は内部的に保持されても不一致ジオメトリでは提示しない）。リリースバイナリ（`js-engine` 有効）のサイズは 2026-12-31 の macOS arm64 ローカル計測で 13,800,480 bytes（約 13.80 MB、SHA-256 `55037f30…`、HEAD `b0c9d4d` + 作業ツリー、§6.2 参照）。`record_visit` / サイト設定永続化はタブごとの順序付き `PersistWriter`（容量 4096 の非ブロッキング `PersistQueue`（`Mutex<VecDeque>` + `Condvar`）、サイト設定は `(kind, host)` ごと最新値優先・履歴 FIFO、溢れは重複 URL 履歴の合流または最古エントリ破棄、spawn 失敗/切断時は同期フォールバック、`Drop` でクローズ/join）を使い、HTTP キャッシュ / Cookie 永続化は合流書き戻し（Cookie はソフト上限 4096 / ハード上限 16384、ハード上限で最古の非 in-flight を警告付きで破棄。HTTP キャッシュの `clear()` は遅延索引走査をスキップして同期クリア後にディスク削除を待ち、stale in-flight は generation で破棄、`load_disk_index` は孤立 `.body`/残存 `.tmp`/壊れた `.meta`/重複 stem/予算 eviction 済み stem を削除）を使う。Chrome レイヤーキャッシュは手動 `Hash` の厳密な入力シグネチャで未変更層を再利用し、合成済み `Arc<DisplayList>` へ変更層のみ `Arc::make_mut` で差し替える（app は `build_display_list_arc`/`materialized_arc` を使い、旧 `Arc` を先に drop、不変状態では Arc 再利用 + 領域作業省略、所有権付き API は全項目 clone）。ヘッドレス `--dump-dom` / `--dump-layout` は読み込み時描画を省略し、`--headless-render` は PNG 出力時に 1 回だけラスタライズする。内部スクロールはオーバーレイスクロールバー（10 CSS px、つまみ最小 20 px、比例つまみ、専用オーバーレイパスでタイルに焼き込まない、ルート / 子フレームのページと内部コンテナ、つまみドラッグ / トラッククリックで 1 ビューポートページ移動、`scroll` イベント発火）に対応する。スクロールバーの制約は CSS スクロールバースタイル（`scrollbar-color` / `scrollbar-width` / `::-webkit-scrollbar`）非対応、ホバー / アクティブ状態・角丸つまみ・矢印ボタンなし、トラッククリックはつまみジャンプではなく 1 ビューポート分ページ移動、回転 / スキューされたコンテナは軸平行近似、ルートページの表示はページ `max_scroll` に従い `html` / `body` の `overflow: hidden` を参照しない。`overflow: hidden/clip` はスクロール不可、スクロール不可要素の `scrollWidth` / `scrollHeight` はクライアントサイズのまま、`Element.scrollIntoView()` の反映は JS コールバック後（同一コールバック内のジオメトリ読み取りは古い値）。
  - 残作業: パフォーマンスエビデンスの取得（起動時間・ヘッドレス単一フレーム描画・GUI アイドル CPU / RSS は 2026-12-31 最終計測済み（§6.2）。未計測は 10 タブ RSS / インタラクティブな 4K 60fps スクロール — GUI 自動化 / ハーネスなしでは計測不可）、Linux/macOS 実機検証、既知の Web プラットフォーム / レイアウトギャップの解消。パッケージングは `scripts/package.sh`（`BROWSER_BIN` / `BROWSER_TARGET_TRIPLE` 上書き対応）を `.github/workflows/release.yml` がランナーごとに実行し、生バイナリ（`browser-<version>-<target>.tar.gz`）に加えて macOS `.app.tar.gz` / Linux `.AppDir.tar.gz`（任意で `.AppImage`）を生成・`SHA256SUMS` に含めて公開する（[3.2 ローカルパッケージング](#32-ローカルパッケージング)）。CI でもリリースビルド直後にパッケージングのスモークテストを実行する。Windows は Tier 2 で対象外。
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
- **ローカル検証（2026-12-30, macOS arm64, HEAD `6a0b622` + スクロールバー作業ツリー）**: `cargo build --release --locked -p browser-app` を再実行（変更クレート再ビルド 54s）→ 12,576,720 bytes、SHA-256 `f7973931…`、`--version` は `Browser 0.1.0`（スクロールバー前の 2026-12-30 記録は 12,560,160 bytes / `ad2775af…` と 12,493,984 bytes / `c3ecaa37…`）。`scripts/bench.sh`: blocker 50,000 ルール compile 18.96 ms / avg_check 2031 ns（100,000 回、blocked 25,000）、ヘッドレス描画 `basic.html` wall=0.126 s（PNG 31,918 bytes）。パッケージング確認（スクロールバー前の記録）: `scripts/package.sh macos --skip-build` → `dist/Browser.app`（`plutil -lint` OK、`Contents/MacOS/browser --version` = `Browser 0.1.0`）と `dist/browser-0.1.0-aarch64-apple-darwin.app.tar.gz`（6,117,022 bytes）。当時は本 macOS arm64 ホストで既存 3 件（`frames_tests::child_hover_style_coalesces_into_tick`、`frames_tests::frame_interaction_hit_hover_wheel_find_selection_copy`、`sticky_tests::cached_sticky_overlay_with_text_and_translucency_matches_full_render`）のみ失敗していたが、2026-12-31 の最終作業（§6）で全て修正済み。内部スクロール / Shadow DOM テスト（`inner_scroll_tests` 9 件、`js_tests` 61 件、`browser-css` 110 件 = 44 unit + 49 cascade + 17 selectors、`:host-context` のカスケード / 詳細度 / セレクタテストを含む）は targeted 実行で成功。スクロールバー追加テスト: `crates/browser-layout/tests/scrollbars.rs` 8 件、`crates/browser-engine/tests/scrollbar_tests.rs` 5 件 + `js-engine` ゲート 1 件。当時は上記 3 件のみ失敗していたが、2026-12-31 の最終作業（§6）で修正され、現在は 0 failed。

- **性能・検証（2026-12-31 旧パス, macOS arm64, HEAD `d410861` + 作業ツリー）**: この計測は最終パス前の履歴。最新の計測・検証結果は §6.2 を参照（リリースバイナリ 13,800,480 bytes / SHA-256 `55037f30898fd6c24f55a69bcf0d9ce684bef98edebae8f085afa503d9c9c474`、`cargo test --workspace --all-features --no-fail-fast` 1026 passed、`--no-default-features` 910 passed）。旧パスは 13,800,464 bytes（`64396445…`）、989 passed。旧 `800a693` 計測は置き換え済み。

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

- **ペイント専用ホバー**: `browser-css` の `StyleDiff` / `diff_style_trees_with_nodes` が計算スタイル差分を `Unchanged` / `PaintOnly` / `LayoutAffecting` に分類し、`compute_styles_reusing` は等価な `Arc<ComputedStyle>` を共有する。`browser-layout::LayoutTree::update_styles_paint_only` はボックス / テキスト / マーカーの `Arc<ComputedStyle>` を差し替えて `PaintOnlyUpdate::{Partial, Full, Unsupported}` と旧 / 新視覚境界を返す。opacity/z-index は変換付き `subtree_visual_bounds`、transform 変更は `node_visual_matrix` / `box_visual_matrix`（祖先/自身の変換行列、transform-origin、内部スクロール変換、クリップ脱出補償、box-shadow/outline/テキスト断片/マーカー、入れ子 transform、インライン断片）で旧/新サブツリー境界を計算して部分タイル無効化する。`VisualViewport`（`root(scroll)`/`frame(scroll)`）をペイント専用更新・視覚行列/境界・`frame_content_matrix`・選択矩形・`visual_rect_for_node_rect` に通す。`box_visual_matrix` は painter の transform/clip スタックを反映して sticky/fixed 変換（実効スクロール反転、フレーム内レイアウトは自ビューポートスクロール）・ローカル空間のクリップ脱出補償・回転/スキューされたクリップ脱出絶対配置を解決し、`subtree_visual_bounds` は sticky/fixed 子孫で打ち切らず、防御上限は 65,536 box / 深さ 2048（box tree 最大深さ 1024）。背景画像 URL の変更は `PageImageResolver` / `FrameImageResolver` で変更ボックスの画像情報を再解決して再レイアウトなしで反映する（文書ロード時にロード済みの URL は表示、hover 専用の未ロード URL は取得せず画像なし。現状のフル再レイアウトと同じ挙動）。hit testing は更新済みボックススタイルを消費し、display list 再構築時にオーバーレイ層を破棄する。ルートホバーは再レイアウトせず display list を部分再構築し、旧 / 新矩形のタイルだけを無効化してオフスクリーンタイルを保持、`paint_scroll_frame` でシードせず描画する。変更 html/body キャンバス、非平行移動 transform とクリップ脱出スクロール補償の併用、不正ジオメトリ、上限超過は `Full` へフォールバックし、レイアウト影響差分は全再レイアウトする。
- **部分スクロール / 選択無効化**: 検索次 / 前移動の自動スクロールは変更された内部コンテナ / 子フレームと旧 / 新ルートハイライト矩形だけを部分無効化する。子ローカル JS リアルムの要素スクロールは `ChildHostEffects.scrolled_frames` がレイアウト dirty なフレームと分離している場合に子フレーム内容矩形の部分 display list / タイル無効化を使い、ルート CSS transform 下でも `root_frame_viewport_rect`（`frame_content_matrix` でフレーム内容矩形を変換写像）で子フレーム外のルートタイルを保持する。選択ドラッグと解除は変換対応 `LayoutTree::selection_visual_rects` / `visual_rect_for_node_rect` の旧 / 新ハイライト矩形だけを部分無効化する。子ホバー / 子選択は入れ子フレーム content matrix・子ページスクロール・子ビューポートクリップ・祖先/ルート transform・内部スクロールを通して写像し、`map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決（レイアウトエンジンは子レイアウトを zoom 1.0 で構築、写像ヘルパは単体テスト済み、統合テストはルート 200% zoom をカバー）、クリップ外の子矩形は `Rect::ZERO` でタイルを保持しつつ display list を再構築してオーバーレイキャッシュを破棄する。`apply_rect_composition` がルート矩形 + 子変更を合流し、ルート選択のクリア/置換・子選択クリア・子フォーカス変更・子コントロール/キーボード/テキスト/ファイル編集を部分無効化、子ホバーのレイアウト変更は `apply_child_rect_composition` を通る。`rebuild_display_list_after_scroll` は transform レイアウトを一律拒否しない。子ナビゲーション/ロード、lazy ロード/trim、JS/ルート DOM 変更、ルートフォーカス変更、未解決ジオメトリ、`repaint_composed` フォールバック、非表示タブのフォーカス要求、非可逆/未解決 transform、欠落ジオメトリは全体リセットへフォールバックする。
- **非葉フレームの clone 削減**: `frames.rs::compress_frame_display_list` は非葉フレーム自身の display list を全 `DrawFrame` で `SubList` セグメントへ分割し、項目を move して再利用する。各セグメントと各 `DrawFrame` は開いている clip / transform / opacity / viewport / sticky / fixed マーカーの balanced なコピー（外側から内側の push、逆順の pop）でラップし、paint 順、overlay 抽出、`StaticOnly` / `ScrollbarsOnly`、hit testing、項目予算、serde を維持する。正確な出力項目数見積り、最大深さ 1024、展開上限 `min(256 * len + 16_384, 1_000_000)`、リスト末尾の未閉スコープは末尾で閉じる（描画結果不変）、深さ 0 の余剰 pop は balanced 区間間の verbatim バリア、種類不一致のスコープのみ項目単位 clone にフォールバックする。
- **バックグラウンド永続化**: タブごとの順序付き `PersistWriter`（`persist-writer-{tab}`、`PersistQueue`（`Mutex<VecDeque>` + `Condvar`、容量 4096）、`Arc<Mutex<Storage>>` を所有、enqueue は非ブロッキング、サイト設定は `(kind, host)` ごと最新値優先・履歴は FIFO、溢れは重複 URL 履歴をその場で合流（最新タイトル、FIFO 位置維持）しそれ以外は最古の保留履歴（全設定なら最古エントリ）を警告付きで破棄、closed/dead ワーカーまたは spawn 失敗時は同期フォールバック、`Drop` はキューを閉じて join、メモリ内サイトポリシーは即時反映）が `record_visit` / `persist_site_js` / `persist_site_blocker` を処理する。`HttpCache` は `PendingWrite` / `dirty` / `pending_removals` / Condvar による合流書き戻し（キーごと 1 `DiskSlot`、非ブロッキング `put`、最新 body 優先、pending も `l2_bytes`/ディスク予算/LRU に計上、eviction/collision 順序維持、stale/evicted in-flight 完了の孤立ファイル削除、書き込み失敗時の `.tmp`/`.meta`/`.body` 掃除と slot 破棄、`get` body 読み取り eviction の `(stem, generation, pending.is_none())` ガード、同期 `clear()` は遅延ディスク索引走査をスキップしメモリ/dirty/pending-removals を同期クリア後にライタのディスク削除を待ち（同期契約維持）、stale in-flight は generation で破棄、`load_disk_index` は孤立 `.body`/残存 `.tmp`/壊れた `.meta`/重複 stem/予算 eviction 済み stem を削除、`flush`/`Drop` drain、`put_is_nonblocking`/`disk_index_loaded`、索引ロード後は直接 `put` それ以外は `spawn_blocking`、`cache_stats_async`、`file://` は `spawn_blocking`）を使う。Cookie は合流 `CookieQueue` + Condvar ライタ（キー `(domain,path,name)` 最新 upsert/削除優先、キー間は初回挿入 FIFO、in-flight 分離、pending はソフト上限 4096（警告 1 回で拡張、通常飽和では同期プランにフォールバックせず閉じたワーカーのみ）・ハード上限 16384（最古の非 in-flight を警告付きで破棄、evict 不能なら新規書き込みを破棄し `dropped` カウント）、`Storage::persist_cookies_batch` トランザクション、`document.cookie` は enqueue + 耐久フラッシュ、`Drop` drain）を使う。`Transport` は TLS コネクタ構築を `spawn_blocking` へ移し、検証/遅延性は不変。ストレージのホットな文は `prepare_cached`（ブックマーク CRUD、履歴削除/件数、ダウンロード CRUD、Cookie clear/purge、`clear_history`/`clear_session`）を使い、`clear_all_data` はトランザクション内の単一 `execute_batch`。
- **Chrome レイヤーキャッシュ**: `browser-ui::cache::ChromeLayerCache` は bars / tabs / nav / find / suggestions / panel / status の 7 層を、`UiAction` の手動 `Hash`（Point 正規化ビット）と描画に影響する入力だけに絞った層別シグネチャでキャッシュする（Debug 文字列割り当てなし）。`build_display_list_if_changed_arc` / `current_display_list_arc` は合成済み `Arc<DisplayList>` を返し、変更時は未変更層を move、変更層のみ `Arc::make_mut` の copy-on-write で合成リストへ splice し、遅延キャッシュをリセットするため `DisplayList` を再作成する。app は `chrome_dl: Option<Arc<DisplayList>>` を保持して再構築前に旧参照を drop し、キャッシュの一意性を保つ。`BrowserUi::build_display_list_arc` / `ChromeLayerCache::materialized_arc` を app が使い、`refresh_chrome_display_list` は `Arc::make_mut` の in-place splice 前に旧 Arc を drop、不変状態では Arc を再利用して領域作業を省略する（`update_chrome_cache` 早期 return）。所有権付き `build_display_list*` API は従来どおり全項目を浅く clone する。
- **フレームバッファ再利用**: `UiToEngine::RecycleFrameBuffer { tab_id, pixels: Vec<u8> }`（serde round-trip、本番はプロセス内 std mpsc）を追加。`crates/browser-engine/src/frame_pool.rs` は最大 4 本 / 64 MiB 保持（タブ単位）、単体 256 MiB（64 MiPixel RGBA8）上限で、64 MiB 超のバッファは単体プールとして受け入れ（より小さいバッファを evict、8K クラスを再利用）、空/4 非整列/容量超過を拒否し、厳密長一致・FIFO eviction・古いバイト列返却（呼び出し側が全上書き）を行う。`PageEngine::recycle_frame_buffer` / `frame_pool_stats` を提供し、非表示タブはプールを保持（`set_visibility(false)` ではクリアしない）、リサイズで可視/非表示ともプールを破棄、`TabSlot::replace_frame` は旧フレームのバイト長が新フレームと一致する場合のみ recycle、CloseTab / SuspendTab / trim_memory で破棄、プールバイト数は `memory_stats().other_bytes` に計上、worker は recycled コマンド数を数え、recycle はイベントを出さない。`ScrollTileCache::assemble` はプールを受け取り全バイトを上書きし、フルペイントは `Rasterizer::render_into` + `frame_dimensions`（`render_full_frame_with_pool`、Pixmap `from_vec` がバッファをクリア）を使う。リージョン/タイル/オーバーレイ/レイヤー描画とエンジン保持の `last_frame` clone は通常割り当て。app/tabs は FrameReady 置換、stale/バックグラウンドフレーム、上書きされたキュー済みフレーム、タブ切替/バックグラウンド/復元/サスペンド/クローズ/終了で旧フレームを recycle する。テスト: プール境界/再利用/stale 上書き、描画正当性 + 再利用統計、tabs recycle 経路、IPC serde。
- **ラスタライザのタイル/フル描画パリティ**: `build_path_clip` は回転/スキューされたクリップのマスクを実際の変換パス溢れ量でパディング（`MAX_CLIP_MASK_PAD` 上限）。`fill_logical_rect` / `canonical_shape_bbox` は回転/スキュー形状を `MAX_SHAPE_SCRATCH_PIXELS` 以内なら形状境界だけに依存するタイル非依存スクラッチへ描画し、超過時はクリップ済みスクラッチへフォールバックする。`OverlayLayer` は不透明領域のみ `parts` に保存し、半透明の切り抜き領域は `direct` に記録して既存フレーム画素へ直接描画（`composite_overlay_layer_with_list`）することで、逐次グリフブレンド丸めをフル描画と一致させる。不透明スコープはキャッシュする。
- **フォント共有の評価（コード変更なし）**: `browser-gfx/src/text.rs` の `SYSTEM_FONT_TEMPLATE` が OS フォント走査をプロセスで 1 回だけ行い、各タブの `FontState::load` は fontdb/ファミリメタデータを clone して遅延初期化する。生きた `FontSystem`/`fontdb::Database` の共有は unsafe / 直列化が必要（cosmic-text 0.19 は DB を値所有、タブ単位の Web フォント登録は `db_mut`、可変キャッシュは `&mut` を要求）なため行わず、テンプレート + 遅延 clone を維持する（必要なら上流の Arc/COW を推奨）。
- **ヘッドレス描画**: `EngineConfig::paint_on_load` は既定 `true`。ヘッドレス `--dump-dom` / `--dump-layout` は `false` で読み込み、`--headless-render` も `false` で読み込んで PNG 出力時に 1 回だけラスタライズする。
- **テスト**: `browser-css` のスタイル差分 / 再利用、`browser-layout` のペイント専用更新 / 選択矩形 / `VisualViewport` / `box_visual_matrix`（sticky/fixed・回転/スキューされたクリップ脱出）/ `map_child_rect_through_frame`（任意の子 zoom）/ 65,536 box・深さ 2048 上限、`browser-engine` のペイント専用ホバー（再レイアウト省略・タイル無効化・transform/opacity/z-index/背景画像 URL・4K シード省略・レイアウト影響ホバー）、検索次移動 / 子ローカル JS スクロール（ルート transform 下を含む）の部分無効化、`apply_rect_composition`/`apply_child_rect_composition`（ルート選択・子選択・子フォーカス・子編集・クリップ外 `Rect::ZERO`・ルート 200% zoom）、非葉フレームの `SubList` 展開 / overlay / hit / 予算 / 開いたスコープ内ラップ / 最大深さ 1024・展開上限・未閉スコープ・余剰 pop バリア、PersistWriter（容量 4096・設定合流・履歴 FIFO・溢れ合流/破棄・同期フォールバック・drop join）/ HttpCache（`clear()` 同期契約・generation・索引 pruning）/ CookieWriter（ソフト 4096・ハード 16384・`dropped`・in-flight 分離・キー内順序）、Chrome レイヤーキャッシュの Arc splice / `materialized_arc` / 再利用 / 無効化、フレームバッファプールの境界/再利用/64 MiB 超単体受入れ/非表示保持/リサイズ破棄/`replace_frame` 長一致/タブ経路、ラスタライザの回転クリップ/形状パリティ、アイドル `next_loop_wake` ヘルパをテストする。

## 6. 2026-12-31 追記（その3）

最終作業（HEAD `d410861` + 作業ツリー、コミット前）の検証結果と引き継ぎ規約。

### 6.1 修正した既知の macOS arm64 テスト失敗（3 件）
- `frames_tests::child_hover_style_coalesces_into_tick`: テストのサンプル座標をグリフ上からリンク背景上へ移動（挙動変更なし）。
- `frames_tests::frame_interaction_hit_hover_wheel_find_selection_copy`: テスト CSS に `#ctext{display:inline-block}` を追加してフォントメトリクス非依存化し、**実エンジンバグを修正**。`PageEngine::scroll_targets` が直接ルート子フレームを `doc.parent.unwrap_or(FrameId::ROOT)` で連鎖させ、ホイール残差分がルートページへ到達するようにした。
- `sticky_tests::cached_sticky_overlay_with_text_and_translucency_matches_full_render`: オーバーレイキャッシュは完全不透明領域のみ保存し、半透明の切り抜き領域は `OverlayLayer::direct` に記録して既存フレーム画素へ直接描画（`composite_overlay_layer_with_list`）して逐次グリフブレンドを厳密一致させた。不透明スコープは従来どおりキャッシュする。

### 6.2 最終検証（2026-12-31, macOS arm64, HEAD `b0c9d4d` + 作業ツリー、コミット前）
- `cargo fmt --all -- --check` clean、`cargo clippy --workspace --all-targets --all-features -- -D warnings` clean、`cargo check --workspace --no-default-features` clean（既存の `browser-js` 未使用 `browser-dom` manifest 警告のみ）。
- `cargo test --workspace --all-features --no-fail-fast`: **1026 passed / 0 failed / 0 ignored**。`cargo test --workspace --no-default-features --no-fail-fast`: **910 passed / 0 failed / 0 ignored**。`cargo test -p browser-net`: 118 passed、`cargo test -p browser-storage`: 24 passed、`scroll_perf_tests`: 7 passed、`rendering_tests`: 51 passed。
- リリースビルド `cargo build --release --locked -p browser-app`: 74.01 s → **13,800,480 bytes**、SHA-256 `55037f30898fd6c24f55a69bcf0d9ce684bef98edebae8f085afa503d9c9c474`、`--version` = `Browser 0.1.0`。
- CLI 起動時間（20 回）: median **4.021 ms**（min 3.732 / max 4.557）。
- 遅延 TLS: `file:` ページ読み込みで `TLS root store ready` ログ **0 回**。
- `--headless-render` ウォーム中央値（PNG bytes は baseline と byte-identical）: empty 1024x768 **5.940 ms** / ピーク RSS 15,695,872 B / PNG 17,014 B、empty 3840x2160 **13.154 ms** / 46,383,104 B / PNG 166,438 B、`basic.html` 1024x768 **32.457 ms** / 20,250,624 B / PNG 31,919 B、`basic.html` 3840x2160 **40.762 ms** / 50,790,400 B / PNG 181,310 B。
- Dump ウォーム中央値（1024x768）: empty `--dump-dom` **4.751 ms** / `--dump-layout` **4.901 ms**、`basic.html` `--dump-dom` **30.437 ms** / `--dump-layout` **31.338 ms**。
- `scripts/bench.sh`: blocker 50,000 ルール compile **18.435958 ms** / avg_check **717 ns**（100,000 チェック、blocked 25,000、estimated_bytes 10,962,547）、ヘッドレス描画 `basic.html` wall **0.035 s**（PNG 31,919 B）、バイナリ 13,800,480 bytes。
- GUI アイドル（macOS arm64、隔離 HOME）: **アイドル CPU スピンを修正**。原因は winit 0.30 macOS の `EventLoopProxy::clone()` が `about_to_wait` ごとに CFRunLoop ソースを生成/登録していたこと。現在はワーカーが単一 `Arc<EventLoopProxy>` を `Arc<Mutex<Option<Arc<EventLoopProxy<AppEvent>>>>>` で共有し、`register_worker_wakes` は全ワーカー登録後に早期 return、`next_loop_wake` はアイドルのアクティブのみタブで `None` を返して `ControlFlow::Wait` にする（ダウンロード/ロード 16 ms、バックグラウンドワーカー 1 Hz、dirty セッション debounce、セッション期限超過は debounce 後に再試行）。修正後: `about:blank` 6 秒 `top -l 4` で CPU **0.0/0.0/0.0/0.0 %**、RSS **193,072 KiB**、footprint **76 MB**（peak 108 MB）。`basic.html` で CPU **0.0/0.0/0.0/0.0 %**、RSS **193,536 KiB**、footprint **89 MB**（peak 115 MB）。以前は約 100% CPU。RSS の下限は macOS フレームワーク / WindowServer / softbuffer / CoreAnimation が支配的で、アプリヒープは小さい（フレーム + softbuffer / CGImage のピクセルバッファで約 30 MiB）。
- ホスト負荷: 約 8.87 → 4.81（10 コア）。計測タイミングはノイズを含むが、決定的な出力（PNG / dump）は一致。
- 未計測 / 追加の GUI 自動化・CLI なしでは計測不可: 10 ロード済みタブ RSS（10 行のセッション復元はアクティブタブのみロード）、インタラクティブな 4K fps（既存 `scroll_perf_tests` はフレーム毎の時間を出力しない。4K ヘッドレス単一フレームはインタラクティブ fps ではない）。

### 6.3 引き継ぎ不変条件
- レイアウト幾何は未ズーム CSS px、ビューポートは論理 post-zoom px、ポインタ IPC は論理ビューポート px、`RenderedFrame` は物理 px の straight RGBA8。
- `transform` / `transform-origin` と個別 `translate` / `rotate` / `scale` は視覚のみ（`PushTransform` + 逆変換 hit testing）。レイアウト矩形を書き換えない。
- sticky / fixed / スクロールバーをコンテンツ固定タイルに焼き込まない。静的タイルは `RenderPass::StaticOnly`、overlay 境界/シグネチャ変化でキャッシュ overlay layer を無効化。`OverlayLayer` は不透明領域のみキャッシュし、半透明領域は `direct` へ直接描画する。
- 1 タブ = 1 OS スレッド、`PageEngine` は `!Send`。ライブラリクレートは `#![forbid(unsafe_code)]`、本番コードで unwrap/expect/panic 禁止、winit メインスレッドをブロックしない。防御的上限を維持する。
- 部分無効化は `VisualViewport`、`update_styles_paint_only` の変換付き境界、`node_visual_bounds` / `frame_content_matrix`、`map_child_rect_through_frame`（sticky/fixed 祖先・任意の子レイアウト zoom・クリップ外は `Rect::ZERO`）、`apply_rect_composition` / `apply_child_rect_composition`、`root_frame_viewport_rect` を通す。非可逆/未解決 transform、欠落ジオメトリ、lazy/stale 子リスト、境界未解決、子ナビゲーション/ロード、lazy ロード/trim、JS/ルート DOM 変更、ルートフォーカス変更、`repaint_composed` フォールバック、非表示タブのフォーカス要求は全体リセットへフォールバックする。
- 非葉フレーム圧縮は全 `DrawFrame` を `SubList` セグメント化し、各セグメントと `DrawFrame` を開いている clip/transform/opacity/viewport/sticky/fixed マーカーの balanced コピーでラップする。正確な出力項目数見積り、最大深さ 1024、展開上限 `min(256 * len + 16_384, 1_000_000)`、未閉の末尾スコープはリスト末尾で閉じる（描画結果不変）、深さ 0 の余剰 pop は balanced 区間間の verbatim バリア、種類不一致のスコープのみ verbatim フォールバック。
- `PersistWriter` はタブごとの順序付き `PersistQueue`（`Mutex<VecDeque>` + `Condvar`、容量 4096）で enqueue は非ブロッキング。サイト設定は `(kind, host)` ごと最新値優先・履歴は FIFO、溢れは重複 URL 履歴のその場での合流（最新タイトル、FIFO 位置維持）または最古エントリの警告付き破棄。closed/dead ワーカーまたは spawn 失敗時は同期フォールバック、`Drop` でクローズ/join。HTTP キャッシュは `clear()` で遅延索引走査をスキップしメモリ/dirty/pending-removals を同期クリア後にディスク削除を待ち、stale in-flight は generation で破棄、`load_disk_index` は孤立 `.body`/残存 `.tmp`/壊れた `.meta`/重複 stem/予算 eviction 済み stem を削除。Cookie はソフト上限 4096 / ハード上限 16384、ハード上限で最古の非 in-flight を警告付きで破棄（evict 不能なら新規を破棄し `dropped` カウント）、in-flight 分離・キー内順序・初回挿入 FIFO を維持する。
- `ChromeLayerCache` は合成済み `Arc<DisplayList>` を所有し、変更層のみ `Arc::make_mut` で差し替える。app は `BrowserUi::build_display_list_arc` / `ChromeLayerCache::materialized_arc` を使い、旧 `Arc` を再構築前に drop、不変状態では Arc 再利用 + 領域作業省略（`update_chrome_cache` 早期 return）、所有権付き API の浅い clone と区別する。
- フレームバッファプールはタブ内最大 4 本 / 64 MiB 保持、単体 256 MiB（64 MiPixel RGBA8）上限、64 MiB 超は単体プールとして受け入れ（小バッファを evict）、厳密長一致、FIFO eviction、古いバイト列返却、非表示タブは保持（`set_visibility(false)` でクリアしない）、リサイズで可視/非表示とも破棄、`TabSlot::replace_frame` は旧フレーム長が新フレームと一致する場合のみ recycle、CloseTab/SuspendTab/trim_memory で破棄、`other_bytes` 計上を維持する。

### 6.4 残存制限
- ペイント専用 transform / opacity / z-index は、変更 html/body キャンバス、非平行移動 transform とクリップ脱出スクロール補償の併用、不正ジオメトリ、65,536 box/2048 depth 上限で `Full` にフォールバックする（sticky/fixed 変換と回転/スキューされたクリップ脱出絶対配置は `box_visual_matrix` が解決、`subtree_visual_bounds` は sticky/fixed 子孫で打ち切らない）。
- hover 専用の未ロード背景画像 URL は取得しない（再レイアウトでも同様に画像なし）。
- 子矩形写像は非可逆/未解決 transform、欠落ジオメトリで子フレーム全体または全体リセットへフォールバックする（sticky/fixed 祖先と任意の子レイアウト zoom は `map_child_rect_through_frame` が解決、クリップ外の子矩形は `Rect::ZERO` でタイル保持）。
- フレーム圧縮は種類不一致のスコープ、深さ 0 の余剰 pop が生む verbatim バリア、展開上限 `min(256 * len + 16_384, 1_000_000)` 超過時に verbatim（項目単位 clone）へフォールバックする。
- `PersistWriter` は容量 4096 の非ブロッキングキューで、溢れ時に重複 URL 履歴の合流または最古エントリを警告付きで破棄する。Cookie はソフト上限 4096 / ハード上限 16384 で、ハード上限時に最古の非 in-flight を警告付きで破棄（evict 不能なら新規を破棄、`dropped` カウント）、通常飽和では同期フォールバックしない（閉じたワーカーのみ）。キー間順序は初回挿入 FIFO。HTTP キャッシュの `clear()` は同期契約を維持。
- フレームバッファプールは 64 MiB 超のバッファを単体プールとして受け入れ、非表示タブでは保持、リサイズ / クローズ / サスペンドでクリアする。
- 所有権付き Chrome display list API は全項目を clone する。タブ間のフォント DB / `FontSystem` 完全共有は行わない（`SYSTEM_FONT_TEMPLATE` + タブごとの遅延 clone、生きた `FontSystem` 共有は cosmic-text 0.19 の値所有 DB / `db_mut` / `&mut` キャッシュのため unsafe・直列化が必要）。
- 10 タブ RSS とインタラクティブな 4K fps は未計測（GUI 自動化 / ハーネスなしでは計測不可）。GUI アイドル CPU 0% / RSS 約 193 MiB は macOS arm64 で計測済み（§6.2）。no-default の全テストスイートも 910 passed で実行済み。
