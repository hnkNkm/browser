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
  - **レイアウト強化**: Table レイアウト（`colspan`/`rowspan`/`border-collapse`）、CSS Grid（`fr`, `repeat`, `minmax`, `grid-template`, `grid-template-areas`, auto トラックの min-content ベース/max-content 伸長、`gap`）、`::before`/`::after`（空 `content:""` を含む）、`@layer`、`position: sticky`、`aspect-ratio`、インライン配置の包含ブロック、クリップを考慮した `content_size`。ページ本文のテキスト選択・コピーは未対応（フォーム入力内のみ）。
  - **セキュリティ＆堅牢化**: 全 DoS リソース上限（HTML/CSS/画像/圧縮ボム）のテスト整備、基本 CSP 適用、`catch_unwind` タブクラッシュ復旧 UI。
- **完了基準**:
  - **Tier 2 ターゲットサイト**（DuckDuckGo HTML 検索、GitHub リポジトリ/Issue 閲覧、一般的なフォーム付きサイト）が実用可能。
  - ファズテスト（壊れた HTML/CSS/画像）でパニック 0 件。

### Milestone 5: JavaScript 段階導入＆v1.0 仕上げ（Tier 3 到達）（進行中）
- **対象クレート**: `browser-js`, `browser-engine`, `browser-ui`
- **実装内容**:
  - `JsEngine` トレイト裏へ軽量 JS ランタイム接続（[ADR-0004](./adr/0004-javascript-strategy.md)）。QuickJS-ng バックエンドと `bootstrap.js` により、DOM 操作、イベント、タイマー、`fetch`/XHR、`localStorage`、`history`、ES modules/importmap（exact/prefix、scopes 未対応）、`DOMContentLoaded`/`load`/`readyState`、主要 Web API、Observer、Range/Selection、`getComputedStyle`、Canvas 2D ピクセルバッファを実装済み。
  - クロスオリジン module fetch は ACAO `*` または一致オリジンを検査し、`fetch`/XHR は same-origin 制限。`document.cookie` はページ内メモリ CookieJar で net/SQLite とは未共有。
  - ヒープ上限（32MB）・基本 100ms + ソース比例予算（512B あたり 1ms、上限 8 秒）の Watchdog・同一ロード 3 回タイムアウト/OOM での JS 無効化・サイト別 JS トグル UI・サスペンド時 VM 完全破棄を実装。ヘッドレスは 2 秒の仮想 settle を実行。
  - **未対応・制約**: `customElements` / Shadow DOM / `DOMParser`、WebAssembly / WebGL / Service Worker / IndexedDB / MSE / 動画、CSS keyframes / animation timeline、クロスオリジン `fetch` / XHR の CORS、Canvas 2D のレイアウト/ペイント合成は未対応。ホバーは `StyleIndex` キャッシュ + 全再計算で、dirty-subtree 増分スタイリングは未実装。リサイズはフルレイアウト/ラスタライズ（GitHub で約 1 秒のことがある）。古いジオメトリのフレームは拒否され、合流後のリサイズフレームが届くまでページ領域が一時的に空白になることがある（旧 `last_frame` は内部的に保持されても不一致ジオメトリでは提示しない）。
  - 残作業: パフォーマンスプロファイリング、Linux/macOS 実機検証、パッケージング（Linux バイナリ/AppImage 相当、macOS `.app` バンドル手順）。
- **完了基準**:
  - 01-requirements.md の全非機能要件（起動 < 200ms、アイドル < 40MB、10タブ < 160MB、60fps スクロール）をベンチマークで実証。

## 2. 現状のサイト別確認

- **GitHub リポジトリページ**: SSR の静的描画は良好。GitHub ホームのヒーローは SSR の `opacity:0` が hydration 前提のため JS なしでは非表示。JS hydration は `customElements` 未対応で停止する。
- **YouTube**: 静的スケルトンとして劣化表示され、動画再生はスコープ外。
- **blood-lang**: 静的レイアウトは Chrome に近い。JS で React がマウントしても Canvas 2D ピクセルはレイアウト/ペイントに合成されず、重い Canvas エフェクトは Watchdog に達することがある。

---

## 3. テスト・検証戦略

### 3.1 クレート別テスト体系

| テスト種別 | 対象 | 内容・手法 |
| --- | --- | --- |
| **単体テスト (`cargo test`)** | 全クレート | HTML トークナイザ/ツリー構築、CSS パーサ/詳細度/カスケード/セレクタ（`@media` 範囲・`:has()`・`@container` 等）、Flex/Block/Inline/Grid ジオメトリ数値検証、Blocker ルール判定、Cookie/URL/キャッシュ検証、SQLite CRUD/FTS5、ダウンロードファイル名サニタイズ |
| **レイアウト＆描画リグレッションテスト** | `browser-layout`, `browser-gfx`, `browser-engine` | テスト HTML のレイアウト座標・DisplayList・PNG ヘッドレス描画を数値/画像検証。ゴールデンスナップショットファイルは持たず、各テストが期待値を直接検証。CI 上で X11/Wayland なしでも実行可能 |
| **実サイト・コーパススモークテスト** | `browser-engine` | ローカル fixture（`tests/fixtures/` の HTML/CSS/フォント等）をロードし、パニックなし・レイアウト座標・フォント登録・リソース上限を検証。外部ネットワーク非依存 |
| **セキュリティ・ロバストネステスト** | `browser-html`, `browser-css`, `browser-blocker`, `browser-net`, `browser-engine` | 極端なネスト HTML、不正 UTF-8、巨大サイズヘッダ画像、循環 `var()`、`@import` ループ、WOFF2 ヘッダ上限、パストラバーサルファイル名、JS Watchdog/CORS に対する境界テスト |
| **性能・メモリ計測** | `browser-app`, `browser-blocker`, `browser-layout` | `scripts/bench.sh` によるブロッカー・ヘッドレス描画・バイナリサイズ計測と、`crates/browser-blocker/examples/bench.rs` の手動ベンチ。`criterion` 等の外部ベンチクレートは未使用 |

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
   - カスタムプロパティは `Arc<CustomProps>` の持続チェーンで共有し、要素ごとの全マップ複製を避ける。ホバー再計算は `StyleIndex` キャッシュ + 全再計算で、dirty-subtree 増分スタイリングを前提にしない。
   - Web フォントは WOFF1/WOFF2（`wuff 0.2.10`, ADR-0005）/TTF/OTF + `local()` とし、WOFF2 は展開前ヘッダ検証と 8 MiB 上限を維持する。インライン SVG は resvg の置換リーフで、文書 CSS・登録済み Web フォント・外部 href は渡さない。
   - JS の ES module クロスオリジン取得は ACAO `*` または一致オリジンのみ許可し、`fetch`/XHR は same-origin 制限を維持する。`customElements`/Shadow DOM/`DOMParser`、WebAssembly/WebGL/Service Worker/IndexedDB/MSE/動画、CSS keyframes/animation timeline は v1 スコープ外とする。
3. **テストフィクスチャ配置とヘッドレス検証**
   - テスト用 HTML/CSS/フォント fixture は `tests/fixtures/` に外部ネットワーク非依存で配置する（ゴールデンスナップショットは持たない）。
   - Milestone 0〜1 の段階で `--dump-dom`, `--dump-layout`, `--headless-render <out.png>` を実装しておくことで、GUI が無い環境や自動化エージェント環境でもレンダリング結果を確実に自己検証できる。
4. **設計変更時のルール**
   - 実装過程で外部クレート選定やアーキテクチャ方針を変更する必要が生じた場合は、対応する `docs/adr/` を更新（または新規 ADR を追加）し、理由とトレードオフを残すこと。
