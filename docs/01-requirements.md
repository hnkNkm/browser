# 01. 要件定義

## 1. 背景と目的

現代の主流ブラウザ（Chromium / Firefox 系）は、あらゆる Web API・WebGPU・DRM・拡張機能エコシステムを網羅する代償として、数タブ開いただけで 1GB 以上のメモリと大量のバックグラウンド CPU リソースを消費する。

本プロジェクトは、**Rust でフルスクラッチ実装する軽量 Web ブラウザ**を構築し、ドキュメント閲覧・技術調査・記事読書・軽量な Web ツール利用など「Chromium が必須ではない日常シーン」において、高速起動・超省メモリで実用できる選択肢を提供することを目的とする。

---

## 2. 対象プラットフォーム

| プラットフォーム | 優先度 | 対象環境 | 備考 |
| --- | --- | --- | --- |
| **Linux** | Tier 1（初期対応） | x86_64 / aarch64、Wayland & X11 | fontconfig、XDG Base Directory 準拠 |
| **macOS** | Tier 1（初期対応） | Apple Silicon (aarch64) / Intel (x86_64)、macOS 13+ | CoreText、Retina HiDPI、`Cmd` キー規約、`~/Library/...` |
| **Windows** | Tier 2（将来対応） | x86_64 / aarch64、Windows 10/11 | プラットフォーム抽象層（`browser-platform`）により後方追加しやすい構造を維持 |

---

## 3. 機能要件

### 3.1 コアブラウジング（MVP〜v1）

- **URL ナビゲーション**: `https://`、`http://`、`file://`、`about:`（`about:blank`, `about:newtab`, `about:settings`, `about:memory`）の読み込み
- **標準ナビゲーション操作**: 戻る / 進む（タブごとのセッション履歴スタック）、再読み込み、読み込み中止、リンクのクリック（新規タブで開く含む）
- **HTML / CSS レンダリング**:
  - HTML5 構文解析（エラー回復含む）と日本語を含む UTF-8 / マルチバイト文字・CJK 禁則処理の自然な描画
  - モダンな基本レイアウト（Block, Inline, Inline-Block, Flexbox, Positioned, Table 基本, CSS Grid。`flex-flow`、`grid-template`、数値・負値・span の `grid-area`/`grid-row`/`grid-column`、auto トラックの min-content ベースと max-content 伸長に対応）
  - レスポンシブ表示（ウィンドウリサイズ対応、メディアクエリの範囲構文 `<`/`<=`/`>`/`>=` と `width`/`height`/`device-*`/`aspect-ratio`/`resolution`、`prefers-color-scheme`）
  - CSS 変数（持続チェーンの `Arc<CustomProps>` 共有）、`var()`、`calc()`、`min/max/clamp/env`、モダン単位（`dvh/svh/lvh/dvw/svw/lvw/lh/cqw/cqi/cqh/cqb/cqmin/cqmax`）、`@property` の initial/inherits、`:has()`、`@container` サイズクエリ + コンテナ単位、`color-mix()` srgb/srgb-linear、`inset`、`aspect-ratio`、`text-indent`、空擬似要素 `content:""`、`box-shadow`（近似ブラー/角丸インセット）、`outline`、`object-fit`（`object-position` 未対応）、`text-overflow: ellipsis`、個別 `translate`/`rotate`/`scale`
  - 画像表示（PNG, JPEG, WebP, GIF 静止画）とインライン `<svg>` の resvg 描画（置換リーフ。`<text>` はシステムフォント、ルート `currentColor` 対応。文書 CSS と登録済み Web フォントは resvg に渡さない）
  - 背景グラデーション（linear/radial/repeating）と URL 背景画像（repeat/size/position。複数レイヤーは単一の repeat/size/position を共有し、`background-clip`/`background-origin` は未対応）
  - Shadow DOM（open/closed、named/default/fallback スロット、フラットツリー、`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)` による CSS スコープ、イベント再ターゲット）、宣言的 Shadow DOM（`<template shadowrootmode>`）、`template.content`、`customElements`、`DOMParser`（HTML + 最小 XML）
  - フレーム / iframe ブラウジングコンテキスト（ADR-0007）: `<frameset>` / `<frame>` / `<iframe>`（`InFrameset` / `AfterFrameset` / `AfterAfterFrameset`、void `<frame>`、`<noframes>` raw text + 非表示）、frameset の 2D グリッドと Chrome 互換の `rows`/`cols` トラック配分（裸数値・`Npx`・`%`・`*`/`N*`、fixed → percent → star、余剰は percent 優先で fixed へ再配分）、`srcdoc` / `about:blank` / `loading="lazy"` / `sandbox` / `name`、body `background` のキャンバス伝播、`iframe` 既定 300×150 と置換リーフ、子ビューポート `zoom=1.0`、親 display list への `DrawFrame` / `PushViewport` 埋込。子フレームはタブ共有の `NetClient` / `Storage` / `Rasterizer` / タイルキャッシュ / Web フォント予算を使い、フレームごとのスレッドやタイルキャッシュを持たない
  - フレーム予算・ポリシー: 子フレーム 16 既定 / 32 ハード、深さ 8、8 MiB/フレーム HTML、1 MiB `srcdoc`、合計 16 MiB HTML、DOM / レイアウト / display list 各 100k/フレーム・合計 250k、eager ロード締切 8 秒、オフスクリーン 10 秒 trim。上限超過・失敗・CSP/XFO 拒否は placeholder へ劣化する
- **フォームと基本インタラクション**:
  - `<form>`, `<input>`（text/password/search/url/email/number/checkbox/radio/submit/button/reset/hidden/file）, `<textarea>`, `<select>`, `<button>`、`<dialog>`（show/showModal/close/Escape/close イベント）
  - GET / POST（`application/x-www-form-urlencoded`, `multipart/form-data`）による検索・ログイン等。JS からは `elements`/`submit`/`reset`/`requestSubmit`/`checkValidity`/`reportValidity` と `validity` サブセット（required/email/url/pattern/number range/customError）を提供
  - ページ本文のマウスドラッグ選択・ハイライト、`Ctrl/Cmd+C` コピー、`Ctrl/Cmd+A` 全選択、`selectionchange`、`getSelection().toString()`/`removeAllRanges()`（フォーム入力内の編集・選択も対応）
  - フレームを跨ぐヒットテスト / ポインタ / ホバー / フォーカス / 選択 / 検索 / ホイールスクロールチェインと、`target` 解決（`_self` / `_parent` / `_top` / `_blank` / 名前付き。sandbox の `allow-top-navigation-by-user-activation` と `allow-forms` を強制）
  - ページズーム（拡大・縮小・リセット）

### 3.2 ミニマル標準 GUI（Browser Chrome）

- **単一ウィンドウ＋複数タブ（v1 固定）**: OS フレームバッファ（4K 環境で 1 枚あたり数十 MB）やタイル合成状態の重複を避けるため、v1 は単一ウィンドウ構成に統一する。
- **タブバー**: 新規タブ、タブ切替、タブを閉じる、ピン留め、閉じたタブを戻す（Undo close）、サスペンド状態の視覚表示
- **起動時セッション遅延復元（Lazy Session Restore）**: 終了時のタブ一覧を保持し、次回起動時はアクティブタブ 1 つのみ即ロードし、残りはすべて `Suspended` 状態（メモリ消費 < 200KB/tab）で復元する。
- **アドレスバー（Omnibox）**: URL 入力、未完成 URL の補完（履歴・ブックマーク検索）、検索エンジンフォールバック（デフォルト: JS 不要で超軽量な DuckDuckGo HTML）、HTTPS 状態表示、ブロッカー件数バッジ、JS トグルバッジ
- **ページ内検索**: `Ctrl+F` / `Cmd+F` によるインクリメンタル検索、ハイライト表示、前/次の一致へジャンプ、件数表示
- **ブックマーク**: ワンクリック追加・削除、フォルダ/タグ整理、一覧表示・アドレスバー候補への統合
- **閲覧履歴**: 閲覧履歴の記録・検索・個別/全件削除
- **ダウンロード管理**: ファイルのストリーミング保存、進捗表示、キャンセル、完了一覧、OS の保存先ディレクトリオープン

### 3.3 省メモリ・軽量化特化機能（差別化要件）

- **非アクティブタブの自動サスペンド**:
  - 一定時間操作のないバックグラウンドタブの DOM / Style / Layout / 画像 / JS VM を完全解放し、軽量なスナップショット（URL・タイトル・スクロール位置・履歴・フォーム入力ドラフト）のみを保持する。
  - グローバルメモリ閾値超過時の自動 LRU サスペンド。
  - タブ再選択時に HTTP キャッシュまたはネットワークから即座に復元し、スクロール位置・フォーム内容を戻す。
- **フレームバッファ再利用と永続化の合流**: スクロール / フルペイントで生成する `RenderedFrame` のピクセルバッファをタブ内プール（最大 4 本 / 64 MiB 保持、単体 256 MiB / 64 MiPixel RGBA8 上限）で再利用し、アプリは旧フレームを `RecycleFrameBuffer` で返却する。プールは 64 MiB 超のバッファを単体プールとして受け入れ（8K クラスを再利用）、非表示タブでは保持し、リサイズで可視 / 非表示とも破棄、サスペンド / 終了で破棄する。履歴・サイト設定の永続化はタブごとの順序付き `PersistWriter`（容量 4096 の非ブロッキング `PersistQueue`、サイト設定は `(kind, host)` ごと最新値優先・履歴 FIFO、容量超過 / closed / dead 時は enqueue がコマンドを返し同期適用（黙った破棄なし、dropped カウンタ削除））で行い、HTTP キャッシュと Cookie のディスク書き込みはキー単位で合流（最新値優先）しつつ有界・非ブロッキングに処理する（Cookie はソフト上限 4096 / ハード上限 16384、ハード上限で最古の非 in-flight を警告付きで破棄）。
- **組み込み広告・トラッカーブロッカー**:
  - EasyList / EasyPrivacy 互換サブセット（ドメインルール・サードパーティ判定・リソース種別・例外ルール・コスメティック非表示ルール）をサポート。
  - **通信開始前** にブロックすることで、帯域・CPU・RAM のすべてを削減する。
  - サイト単位のワンクリック ON/OFF（許可リスト）対応。

### 3.4 JavaScript・Web フォントの省リソース標準ポリシー

- **JavaScript（段階的導入・デフォルト Allowlist）**:
  - **Stage 0（MVP〜M4）**: JS 無効（`<noscript>` を正しく表示）でコンテンツ系サイトを最速・最小メモリで閲覧可能にする。
  - **Stage 1〜2（M5〜v1.0）**: `JsEngine` トレイト裏に超軽量な `QuickJS-ng` (`rquickjs`) を組み込む。初期ポリシーは **「デフォルト OFF・サイト単位ワンクリック許可（`allowlist`）」** とし、必要なサイトだけアドレスバーの `[JS]` で恒久許可する（設定で常時 ON へ切替可能）。
  - 実装済み: ES modules / importmap（exact/prefix + scopes）、`fetch`/XHR/モジュールの CORS（プリフライト、`credentials`、リダイレクト、公開ヘッダ、opaque no-cors）、`document.cookie` と `NetClient` の共有 Cookie ジャー（HttpOnly 除外、非セッション Cookie の SQLite 永続化、`SameSite=None` は `Secure` 必須）、クラシックスクリプトの初回レイアウト前実行と初期 `defer`/`type=module` の初回レイアウト後実行、`DOMContentLoaded`/`load`/`readyState`、動的 `<script>`/`<img>`/`<link rel="stylesheet">`、`customElements`（define/get/whenDefined/upgrade、lifecycle、observedAttributes、`:defined`）、`template.content`、`DOMParser`（HTML + 最小 XML、不正時 `parsererror`）、Shadow DOM（open/closed、スロット、フラットツリー、`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)`、イベント再ターゲット、宣言的 Shadow DOM）、主要 Web API（Event 系、DOMRect/ジオメトリ、`getComputedStyle` 拡張 + 擬似要素、Observer の `rootMargin` 単位/負値・`ResizeObserver` box オプション・`IntersectionObserver` ルートスクロールポート、`CSS.escape`/`CSS.supports`、`CSSStyleSheet`/`adoptedStyleSheets`、`Range`/`Selection` と本文選択・コピー、`structuredClone`、`HTMLDialogElement`、フォーム検証サブセット、`history.state`/`popstate`、`window.reportError` 等）、Canvas 2D のレイアウト/ペイント合成（`toDataURL`/`toBlob`/`Path2D`/`getTransform`/`reset`/`createPattern` 等）。子フレームは独立した QuickJS リアルム（既定 4 MiB、`javascript.frame_max_heap_mb` 4〜8 MiB、最大 4 JS フレーム、子プール 16 MiB / タブ合計 256 MiB、ルート上限は子リアルム有無で動的調整）で、クラシック / 外部 / `defer` / `module` / import map、動的スクリプト、`fetch` / マイクロタスク / タイマー / Observer、CSP / ブロッカー、同一オリジンの `contentWindow` / `contentDocument` / `frame.contentWindow` / `frame.contentDocument` / `parent` / `top` / `frames` / `length` / `frameElement` とリモート DOM プロキシ、`postMessage` / `message`（`targetOrigin` 検証、`source` WindowProxy）、クロスオリジン隔離（`contentDocument === null` / `SecurityError`）、`sandbox` 4 フラグ強制に対応。CharacterData/Text/Comment/CDATASection/ProcessingInstruction のグローバルとプロトタイプ、CharacterData の data 操作、Text.wholeText/splitText、MutationObserver の characterData/oldValue、配列ベースのスナップショット `NodeList`/`HTMLCollection`（instanceof/item/namedItem/forEach/iterator）を実装（パーサは現状 Text/Comment のみ生成し CDATASection/PI ノードは未生成、コレクションは live ではない）。CSS keyframes/Web Animations、contenteditable/popover、手動スロット/`delegatesFocus`/`::part` 等は未対応。
  - Watchdog は基本予算（既定 2000 ms、ヒープ既定 0 = 無制限）+ ソースサイズ比例予算（512B あたり 1ms、上限 8 秒）、同一ロードで 3 回タイムアウトまたは OOM で JS を無効化する。明示的な正のヒープ上限が設定されている場合のみ、使用量が現行上限の 85% に達したら GC 後にそのロードの JS を停止して描画済み DOM を保持する（既定は無制限でガードなし）。子フレームは自文書の 3 回タイムアウトまたは OOM でその子リアルムのみ無効化し、ルート JS と他フレームは継続する。1 tick あたりの子 JS は 16 ms で打ち切り、1 ms を超える OS スケジューリング停止は実行時間から差し引く。サイト JS 無効・`allow-scripts` なし・予算超過の子は静的表示となる。ヘッドレスは 2 秒の仮想 settle を実行する。
- **Web フォント（`@font-face` / WOFF1・WOFF2・TTF/OTF・`local()`）**:
  - デフォルトで有効（`load_web_fonts = true`）。WOFF1（zlib 圧縮された sfnt テーブル）、WOFF2（純 Rust の `wuff 0.2.10`、exact-pin、ADR-0005）、生の TTF/OTF を読み込んでテキストエンジンに登録し、`@font-face` の family を解決する。WOFF2 はヘッダの `totalSfntSize` を展開前に検証し、上限超過は展開前に拒否する。
  - `local()` ソースはインストール済みフォントのファミリ名/PostScript 名へエイリアスする。フルネーム（name ID 4）と `@font-face` の weight/style 記述子は扱わない。
  - 展開済みフォントの合計サイズは `memory.web_font_cache_mb`（デフォルト 8 MiB）で上限を設け、設定で読み込みを無効化（システムフォントのみ）可能とする。

---

## 4. 非機能要件（数値目標）

| 指標 | 目標値（Release ビルド） | 計測条件 / 備考 |
| --- | --- | --- |
| **コールド起動時間** | **< 200 ms**（目標 100 ms） | 実行開始〜初回ウィンドウ描画完了（`about:newtab`） |
| **アイドル時メモリ（RSS）** | **< 40 MB** | 起動直後・空タブ 1 つ |
| **実ページ閲覧時メモリ（1 タブ）** | **< 80 MB** | Wikipedia / Rust Docs / 技術ブログ等の標準記事ページ |
| **10 タブ展開時メモリ（サスペンド有効）** | **< 160 MB** | 1 アクティブ + 9 サスペンド（Chromium は同等条件で 800MB〜2GB 級） |
| **サスペンド済みタブの保持コスト** | **< 200 KB / tab** | メタデータ・履歴・スクロール位置・フォームドラフトのみ |
| **リリースバイナリサイズ** | **< 15 MB**（JS 無効時 < 10 MB） | strip 済み単一バイナリ（システムフォント利用）。2026-12-31 のリリースビルド（`js-engine` 有効）は 13,866,688 bytes（約 13.87 MB、SHA-256 `7831e08a…`、HEAD `abaa188` + 作業ツリー）で目標を満たす |
| **スクロール応答性** | **60 fps（16.6 ms/frame 以内）** | 通常記事ページでのホイール/トラックパッドスクロール |
| **ブロッカー判定レイテンシ** | **< 50 μs / request** | 50,000 ルールロード時の URL マッチング |
| **ブロッカー常駐メモリ** | **< 15 MB** | コンパイル済みフィルタインデックス全体 |

> 補足: `browser-gfx` の SVG は resvg の `text` + `system-fonts` 機能を有効化しており、WOFF2 デコーダ（`wuff`）と合わせてリリースバイナリサイズに影響します。
> 補足（2026-12-31 最終計測, macOS arm64）: GUI アイドルは `ControlFlow::Wait` でポーリングせず、`about:blank`（約 5 秒、隔離 HOME）で CPU 0.0/0.0/0.0/0.0 %、RSS 191,344 KiB（約 186.9 MiB）、残留プロセスなし（ホスト負荷約 6.0–8.2 / 10 コアで RSS・タイミングはノイズを含む）。RSS の下限は macOS フレームワーク / WindowServer / softbuffer / CoreAnimation が支配的で、アプリヒープは約 30 MiB（ピクセルバッファ中心）のため、アイドル時 RSS < 40 MB 目標は macOS 実測では満たしません。ヘッドレス計測では `--bench-tabs 10` の各タブ engine total 59,498 bytes / 合計 594,980 bytes・failures 0、ピーク RSS standalone 67,092,480 bytes（wall 0.10 s）/ bench.sh 64,192,512 bytes（wall 0.11 s。ヘッドレス `TabWorker`/`PageEngine` エンジンメモリで winit/softbuffer/ストレージなし）、`--bench-scroll 60 --window-size 3840x2160`（80,000 px 高フィクスチャ、ヘッドレスエンジンの `handle_command`/`FrameReady` 経路、IPC/コンポジタ/softbuffer なし、4K scale 1.0）は standalone p50 1.116 ms / p95 1.278 / max 4.085 ms / 896.02 fps、bench.sh 経由 p50 1.161 ms / p95 1.809 / max 7.282 ms / 861.48 fps。10 タブのフル GUI RSS とインタラクティブな GUI 4K コンポジタ fps は未計測です（ヘッドレスエンジン経路のみ計測。セッション復元はアクティブタブのみロード）。

---

## 5. 実用ターゲットサイト（互換性ティア定義）

フルスクラッチブラウザにおいて「すべての現代 Web サイトを初日から完璧に動かす」ことは非現実的である。実装の優先順位を明確化するため、以下の 3 ティアを定義する。

| ティア | 対象カテゴリ・代表サイト例 | 到達マイルストーン |
| --- | --- | --- |
| **Tier 1（最優先・必達）** | 静的・SSR 中心の情報サイト（Wikipedia、MDN、docs.rs / Rust Book、Hacker News、Lobsters、技術ブログ、個人サイト、Zenn/Qiita 記事閲覧、RFC/仕様書） | Milestone 2〜3 |
| **Tier 2（v0.8 目標）** | フォーム・検索・基本動的要素を含む実用サイト（DuckDuckGo HTML/Lite、GitHub リポジトリ・Issue・PR 閲覧、ニュースサイト、EC 閲覧、軽量フォーラム） | Milestone 4 |
| **Tier 3（v1.0 目標）** | 軽量 JS 依存サイト（一般的なクライアントサイド UI 操作、動的コメント・メニュー、軽量な SPA/HTMX/Alpine.js サイト） | Milestone 5 |

現状の確認例: Google トップの中央レイアウトと FreeBSD ハンドブックの静的表示は良好です。abehiroshi（`https://abehiroshi.la.coocan.jp/`）は Shift_JIS の frameset ページとして左 / 右フレーム（230.22 px / 1048.78 px、17.99% / 81.94%）にメニュー / 本文と body 背景を描画し、左メニューの `target="right"` クリックで右フレームのみ更新・トップレベル履歴不変を確認しています。GitHub リポジトリページの SSR は静的描画が良好ですが、JS 有効時は React のコミット再帰/タイムアウトに阻まれ、hydration は完了しない場合があります（`reportError` / `customElements` / Shadow DOM の初期ブロッカーは解消済み）。GitHub ホームのヒーローは SSR の `opacity:0` が hydration 前提のため JS なしでは非表示のままです。YouTube はデフォルト Allowlist では静的なスケルトンを劣化表示し（パニックなし・JS エラーなし）、JS 有効時は TreeWalker / `setAttributeNS` / 要素別 reflected プロパティ / `Intl` / イベントコンストラクタ / `HTMLMediaElement` スタブ / CSP nonce・全ヘッダ / import map / 動的スタイルシートの `load` イベント等により、ホームの実 UI と watch ページのプレイヤー（再生未対応のエラー表示）・メタデータ・コメント・関連動画が描画されます。watch は既定 256 MiB でサムネイル・コメントまで描画され、128 MiB ではヒープ圧力ガードで JS が停止してサムネイルが割り当てられません（動画再生はスコープ外）。blood-lang は静的レイアウトが Chrome に近く、Canvas 2D はレイアウト/ペイントへ合成されますが、JS の React マウントは部分的で、重いエフェクトは Watchdog（3 回タイムアウトで JS 無効化）やヒープ上限に達することがあります。

---

## 6. スコープ外（v1 時点の明確な Non-Goals）

軽量性と実装現実性を守るため、以下は v1 のスコープ外とする：

- 複数ウィンドウ同時管理（v1 は単一ウィンドウ＋複数タブに統一し、フレームバッファ重複を排除）
- WebGL / WebGPU / 3D Canvas
- WebRTC / 音声・動画ストリーミングのフルメディアパイプライン（EME / Widevine DRM / MSE 含む）
- Chrome / Firefox 互換のブラウザ拡張機能 API（WebExtensions）
- Service Worker / Web Push / IndexedDB / WebAssembly / `crypto.subtle`
- 開発者ツール（Web Inspector）のフル実装（※デバッグ用の軽量 DOM/Layout ダンプ CLI フラグのみ提供）
- クラウド同期（アカウント・ブックマーク同期）
- CSS keyframes / animation timeline / Web Animations API を含む完全な CSS アニメーション、3D Transform、複雑な SVG フィルタ
- contenteditable、popover
- フレームの完全な WPT 準拠と残存制限（ADR-0007）: フレーム内スクロールバー、子フレーム内 `<select>` オーバーレイ、`noresize` / `scrolling`、sandbox の 4 フラグ超（`allow-popups` / `allow-modals` / `allow-downloads` / `allow-pointer-lock` / `credentialless` / CSP `sandbox`）、`X-Frame-Options: ALLOW-FROM`、完全な joint session history（子遷移はトップレベル履歴を push しない近似）、任意のクロスリアルム DOM / グローバル共有 / クロスリアルムイベントリスナー / 共有 `sessionStorage`、フレームごとのプロセス分離・タイルキャッシュ
- Shadow DOM の手動スロット割り当て / `slot.assign`、実 `delegatesFocus`、`::part` / `exportparts`、シャドウ内 `<link>` / `@import`、`clonable` / `serializable` / `getHTML`
- 完全なフォーム制約検証（step / tooLong / tooShort / badInput / radio リスト / FACE）と WPT 完全準拠
