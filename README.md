# Browser

[![CI](https://github.com/hnkNkm/browser/actions/workflows/ci.yml/badge.svg)](https://github.com/hnkNkm/browser/actions/workflows/ci.yml)

Rust でフルスクラッチ実装する軽量・省メモリなデスクトップ Web ブラウザです。単一バイナリ `browser` として、HTML / CSS / レイアウト / ペイントのエンジンをワークスペース内の独立クレートで構築し、`winit` + `softbuffer` + `tiny-skia` による CPU 描画で動作します。Linux と macOS を Tier 1（Wayland 優先・X11 フォールバック）、Windows は将来対応（Tier 2）としています。

設計仕様は日本語の [docs/](docs/README.md) にあり、実装上の規範ドキュメントとして扱います。本 README は利用者・コントリビュータ向けの入口であり、AI アシスタント向けの詳細な規約は [AGENTS.md](AGENTS.md) を参照してください。

## 特徴

- **省メモリファースト**: Arena ベース DOM（`Vec<Node>` + `NodeId(u32)`）と `Arc` 共有の `ComputedStyle` を採用。非アクティブタブは `BackgroundWarm` を経て `Suspended` になり、スナップショットだけを残してエンジンを解放します（ピン留めタブは除外）。画像キャッシュ・グリフキャッシュ・HTTP キャッシュには上限を設けています。
- **フルスクラッチ・モジュラーエンジン**: HTML トークナイザ / ツリービルダー、CSS パーサ・セレクタ・カスケード、レイアウト、DisplayList、ラスタライザを Rust クレートとして自作しています。外部依存はプラットフォーム・ネットワーク・画像デコード・フォントシェーピングなどの基盤に限定し、禁止クレートの方針を [ADR-0001](docs/adr/0001-full-scratch-rust-engine.md) で定めています。
- **通信前ブロッカー**: 広告・トラッカーブロッカーをリクエスト送信前（DNS / TLS 確立前）に評価し、不要な通信とパース・描画を遮断します。組み込みルールに加え、ホスト単位の許可リストとコスメティックルールに対応します。
- **No-JS ファースト + 任意の QuickJS**: JavaScript なしでも静的 HTML / CSS とフォームを閲覧できることを基本とし、`JsEngine` トレイト越しに QuickJS-ng（`rquickjs`）をオプションで組み込みます。`browser-app` のデフォルト機能 `js-engine` は有効ですが、実行ポリシーのデフォルトはサイト単位の許可制（`allowlist`）です。ES modules / importmap（scopes 対応）、CORS `fetch`/XHR、共有 Cookie、`customElements` / Shadow DOM / `DOMParser`、主要 Web API、Observer、Canvas 2D のレイアウト/ペイント合成、本文選択・コピーまで段階的に実装しています。
- **安全性と予測可能な劣化**: コアクレートは `#![forbid(unsafe_code)]` を原則とし、壊れた HTML / CSS や未対応機能でもパニックせずフォールバック表示を維持します。タブワーカー境界の `catch_unwind` により、特定タブのクラッシュをタブ単位のエラー画面に隔離します。
- **CPU レンダリング**: `winit` でウィンドウと入力、`softbuffer` でフレーム提示、`tiny-skia` と `cosmic-text` でラスタライズとテキスト描画を行います。スクロールはコンテンツ固定のタイルキャッシュ（ビューポートに応じた 64–256 MiB の適応予算）で差分描画し、内部スクロール / 子フレームスクロール / 検索次移動 / 子ローカル JS スクロール / ペイント専用ホバー / 選択ドラッグと解除は影響矩形のみタイル無効化してオフスクリーンタイルを保持します（変更 html/body キャンバス・非平行移動 transform とクリップ脱出スクロール補償の併用・65,536 box / 深さ 2048 上限超過・境界未解決などは全体リセット。sticky/fixed の変換と回転/スキューされたクリップ脱出絶対配置は `box_visual_matrix` が解決し、`subtree_visual_bounds` は sticky/fixed 子孫で打ち切らない。transform ホバーは祖先/自身の変換行列で旧/新視覚境界を計算して部分無効化、opacity/z-index は変換付きサブツリー境界、背景画像 URL はロード済み画像を再解決して再レイアウトなしで表示。子フレーム矩形は `map_child_rect_through_frame` で sticky/fixed 祖先と任意の子レイアウト zoom を解決し、クリップ外の子矩形は `Rect::ZERO` としてタイルを保持）。`position: sticky` / `fixed` はキャッシュしたオーバーレイ層としてタイル上に合成します（オーバーレイ層は不透明領域のみキャッシュし、半透明領域は `OverlayLayer::direct` として既存フレーム画素へ直接描画してグリフ合成の逐次丸めを一致させます）。Chrome は 7 層のレイヤーキャッシュ（`UiAction` の手動 `Hash` による厳密な入力シグネチャ）で未変更層を再利用し、キャッシュは合成済み `Arc<DisplayList>` を所有して変更層のみ `Arc::make_mut` で差し替え、物理矩形と内容シグネチャでキャッシュした領域を再利用して変更領域のみ再ラスタライズし、`softbuffer` の `u32` バッファへ直接合成します（テーマ / 論理サイズ / スケール変更で全破棄）。不透明ページ向けの高速パスを持ちます。ホバー再描画はタイルシードを省略し、可視タブのホバーは即時ウェイクします（ポインタ移動バーストは合流）。アイドルのアクティブタブは `ControlFlow::Wait` でポーリングせず、macOS arm64 実測で `about:blank` / `basic.html` とも CPU 0.0%（6 秒 `top -l 4`）、RSS 約 193 MiB（macOS フレームワーク / WindowServer / softbuffer / CoreAnimation が支配的、アプリヒープは約 30 MiB のピクセルバッファ中心）です。フレームのピクセルバッファはタブ内プール（最大 4 本 / 64 MiB、単体 256 MiB 上限。64 MiB 超は単体プールとして受け入れ、非表示タブでもプールを保持し、リサイズで可視 / 非表示とも破棄）で再利用し、旧フレームは `RecycleFrameBuffer` で返却されます。
- **実ページ最適化**: Flex / Grid レイアウトの書き直し、持続チェーンのカスタムプロパティストレージ、ルールバケット最適化、タイル・オーバーレイ合成の改善により、FreeBSD ドキュメントポータルでのレイアウト時間は約 986 ms から約 7 ms に短縮しました（ターゲットページ計測）。同ページでヘッダー / サイドバー / TOC の sticky 表示、Inter / FontAwesome の Web フォント描画、JS 有効時のサイドバー検索が機能します。

## 現在の実装範囲

開発は継続中です。本ブラウザは一般的な Web サイトとの完全な互換性や本番利用を約束するものではなく、未実装の Web 機能に遭遇した場合は読みやすい表示へ劣化することを前提としています。

現時点で確認できる実装は次のとおりです。

| 領域 | 実装済みの内容 |
| --- | --- |
| アプリ / GUI | 単一ウィンドウ・複数タブ（新規 / 閉じる / 閉じたタブの Undo / ピン留め（左端のピン領域へ移動）/ ドラッグ並べ替え（ピン留め / 通常の領域内）/ 切替）、タブのサスペンドと復元、セッションの遅延復元（スクロール位置・履歴・フォーム下書き・ズームを含むライブスナップショット）、オムニボックス（URL・ローカルファイル・検索クエリ、ブックマーク / 履歴候補）、ページ内検索（ナビゲーション後に状態を再計算）、ズーム（0.25x–5.0x）、戻る / 進む / 再読み込み / 停止（進行中の取得を即時キャンセルし直前のページを維持）、ステータス表示（ホバー URL を離脱時にクリア）、テーマ切替（system / light / dark）、IME 入力を含むテキスト入力（オムニボックス / 検索欄への Ctrl+V ペースト対応） |
| ブラウザ機能 | ブックマーク、閲覧履歴（`file:` の閲覧も記録）、ダウンロード管理（進捗表示・キャンセル・ファイルを開く / フォルダ表示、`Content-Disposition: attachment` によるナビゲーション時の自動ダウンロード）、サイト単位のブロッカー許可リストと JS トグル（`file:` ページの JS トグルに対応）、内部ページ（`about:blank` / `about:newtab` / `about:settings` / `about:memory`）。失敗したナビゲーションはエラーページをセッション履歴に追加し、履歴 / インデックスとセキュリティバッジを更新します |
| レンダリング | HTML パース（エラー回復・`<noscript>` 対応、`InFrameset` / `AfterFrameset` / `AfterAfterFrameset` と void `<frame>` / `<noframes>` raw text）、Arena DOM（`DocumentFragment` / `template.content`、`ShadowRoot`、フラットツリー、named/default/fallback スロット、イベント composed path / 再ターゲット）、宣言的 Shadow DOM（`<template shadowrootmode>`）、`<frameset>` / `<frame>` / `<iframe>` ブラウジングコンテキスト（2D グリッド、Chrome 互換の rows/cols トラック配分、`srcdoc` / `about:blank` / `loading="lazy"`、body `background` キャンバス伝播、子 viewport zoom=1.0 と親 display list への `DrawFrame` / `PushViewport` 埋込）、CSS パース / セレクタ / カスケード（`@media` 範囲構文・`@supports`・`@layer`・`@import`・`@property` initial/inherits・`:has()`・`@container` サイズクエリ・`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)` シャドウスコープ・`var()`・`min/max/clamp/env`・`calc()`・`color-mix()` srgb/srgb-linear・トップレベル誤宣言からの回復）、モダン単位（`dvh/svh/lvh/dvw/svw/lvw/lh/cqw/cqi/cqh/cqb/cqmin/cqmax`）、`inset`・`aspect-ratio`・`text-indent`・空擬似要素 `content:""`、持続チェーンのカスタムプロパティ（`Arc<CustomProps>`）、論理 margin/padding、`content: attr()`、`transform` / `transform-origin` と個別 `translate` / `rotate` / `scale`、`flex-flow`、`grid-template` / 数値・負値・span の `grid-area` / `grid-row` / `grid-column`、`box-shadow`（近似ブラー・角丸インセット）・`outline`・`object-fit`（`object-position` 未対応）・`text-overflow: ellipsis`、Block / Inline / Inline-Block / Float / 位置指定（`sticky` / `fixed`、インライン配置の包含ブロック）/ Flexbox（実測クロスサイズ、grow/shrink/min/max freeze、auto margin、自動 min-content 最小値）/ Table / Grid（auto トラックの min-content ベースと max-content 伸長、auto stretch）、`<button>` の子要素レイアウト / ペイント、CJK 改行、DisplayList 生成とタイルラスタライズ、矩形クリップのシザー / 有界マスク、PNG / JPEG / WebP / GIF 画像、背景グラデーション（linear/radial/repeating）と URL 背景画像（repeat/size/position。レイヤー間で単一の repeat/size/position を共有）、インライン `<svg>` の resvg 描画（置換リーフ、`<text>` はシステムフォント、ルート `currentColor` 対応）、`@font-face` Web フォント（WOFF1・WOFF2・生 TTF/OTF、`local()` エイリアス、8 MiB 上限、WOFF2 は `wuff` で純 Rust デコード）、`<dialog>` の簡易トップレイヤー |
| スクロール / 描画 | コンテンツ固定タイルキャッシュ（256×128 物理ピクセル、64–256 MiB 適応 LRU 上限 = 可視タイルグリッド最大 + 予備 2 行をクランプ、欠落タイルの矩形 / ストリップ描画、フルペイントからのシード、小数スクロールの物理ピクセルスナップ、`ScrollTileStats` テレメトリ）、sticky / fixed の表示リストマーカー（`PushSticky` / `PushFixed`）とキャッシュ付きオーバーレイ層合成、子ビューポート用 `PushViewport` / `PopViewport` とビューポートスタック、親タイルキャッシュ所有（子フレームごとのタイルキャッシュなし）、アンカースクロールの sticky ヘッダー分オフセット、Chrome 7 層レイヤーキャッシュ（手動 `Hash` シグネチャで未変更層を再利用、合成済み `Arc<DisplayList>` へ変更層のみ `Arc::make_mut` で差し替え。所有権付き API は削除済みで Arc API のみ（項目 clone なし））とオーバーレイ領域キャッシュ（物理矩形 + 内容シグネチャで再利用、テーマ / 論理サイズ / スケール変更で全破棄）、softbuffer の `u32` バッファへの直接合成と不透明ページ高速パス、非表示タブのレイアウト / ラスタライズ遅延、リサイズ合流と古いジオメトリのフレーム破棄、ホバー変更の合流と可視タブ即時ウェイク（計算スタイル不変時はレイアウト / ペイント省略、`StyleDiff` でペイント専用差分を判定し `LayoutTree::update_styles_paint_only` で再レイアウトせずボックス / テキスト / マーカーのスタイルを更新、ホバー / 子ホバー / lazy 再描画はタイルシード省略）、内部スクロールの増分シフトと、内部 / 子フレームスクロール / 検索次移動 / 子ローカル JS スクロール / ペイント専用ホバー（transform・opacity/z-index の変換付きサブツリー境界、背景画像 URL の再解決を含む）/ 選択ドラッグと解除の部分 display list / タイル無効化（変換付き子フレーム矩形写像、子ローカル JS スクロールのルート transform 対応を含む。変更 html/body キャンバス・非平行移動 transform とクリップ脱出補償の併用・非可逆/未解決 transform・子ナビゲーション/ロード完了・子フラグメントスクロール・lazy ロード/trim・子/ルートフォーカス変更はルートのレイアウト/検索/ジオメトリが解決する場合に部分無効化し、JS/ルート DOM 変更・未解決ジオメトリ（ルート選択/display list を含む）・`repaint_composed` フォールバック・非表示タブのフォーカス要求は全体フォールバック）、`LayoutTree::scrollbar_snapshot` の O(1) 空高速パスと layout epoch / スクロール revision / 子フレーム状態キーのスクロールバーヒットキャッシュ、子フレーム表示リストの `Arc` / `SubList` 再利用（非葉フレームは全 `DrawFrame` で `SubList` セグメント化し、各セグメントと `DrawFrame` を開いている clip/transform/opacity/viewport/sticky/fixed マーカーの balanced なコピーでラップ。最大深さ 1024・展開上限 `min(256 * len + 16_384, 1_000_000)`・正確な出力項目数見積り、リスト末尾の未閉スコープは末尾で閉じる（描画結果不変）、深さ 0 の余剰 pop は balanced 区間間の verbatim バリア、種類不一致のスコープのみ verbatim）、フレームピクセルバッファプール（最大 4 本 / 64 MiB / 単体 256 MiB、64 MiB 超は単体プールとして受入れ、非表示タブは保持、リサイズで可視/非表示とも破棄、サスペンド/終了で破棄）、ラスタライザの回転クリップマスク溢出パディングと回転シェイプのタイル非依存スクラッチ、`DisplayList` のスクロールバー有無キャッシュ、選択ドラッグの y ソート `TextHitIndex` |
| フォーム / 操作 | リンク遷移と新規タブオープン（Ctrl / 中クリック、`file:` / `about:` への制限付き）、`target` 解決（`_self` / `_parent` / `_top` / `_blank` / 名前付き）、同一ドキュメント内のフラグメントリンクスクロール（sticky ヘッダー分を補正）、戻る / 進むでのアンカースクロール位置復元（フレーム URL マップを含む）、スクロール、ヒットテスト（sticky / fixed / transform と子フレームを考慮）、フレームを跨ぐポインタ / ホバー / フォーカス / 選択 / 検索 / ホイールスクロールチェイン、`<input>` 各種（`type="file"` のネイティブファイルピッカーと multipart ファイルパート送信を含む）・`<textarea>`・`<select>`・`<button>`（フォームコントロールのまま子要素をレイアウト / ペイント）、GET / POST（`application/x-www-form-urlencoded` / `multipart/form-data`）、JS フォーム API（`elements` / `length` / named access、`submit` / `reset` / `requestSubmit` / `checkValidity` / `reportValidity` / `validity` サブセット、`invalid` / `submit` / `reset` イベント）、`<dialog>`（show/showModal/close/Escape/close イベント、簡易トップレイヤー）、本文のマウスドラッグ選択・ハイライト、`Ctrl/Cmd+C` コピー、`Ctrl/Cmd+A` 全選択、`selectionchange`、`getSelection().toString()` / `removeAllRanges()`、サスペンド時のフォーム入力ドラフト保存、空白クリックによる入力フォーカス解除 |
| ネットワーク | `http` / `https` / `file` / `about` / `data` の読み込み、`hyper` + `rustls`（HTTP/1.1・HTTP/2、gzip / brotli 展開、リダイレクト制限）、HTTPS-First、メモリ / ディスク HTTP キャッシュ、CSP のパースと適用（`frame-src` / `child-src` / `frame-ancestors` を含む）、`X-Frame-Options`（`DENY` / `SAMEORIGIN`）、ストリーミングダウンロード、`browser-net` の CORS（`fetch` / XHR / モジュール、プリフライト、credentials、リダイレクト、公開ヘッダ、opaque no-cors）、`document.cookie` と共有する Cookie ジャー（HttpOnly 除外、非セッション Cookie を SQLite 永続化、セッション Cookie はメモリのみ、`SameSite=None` は `Secure` 必須、公開サフィックスリストは限定的、CORS レスポンスは共有 HTTP キャッシュをバイパス）、TLS ルートストア / コネクタの初回 TLS 遅延初期化（HTTP / `file:` / `about:` では OS ルートストア非ロード、検証は常に有効）、ディスク HTTP キャッシュの遅延インデックス走査、HTTP キャッシュの合流書き戻し（`PendingWrite` / `dirty` / `pending_removals` / Condvar、キーごと 1 `DiskSlot`、非ブロッキング `put`、pending 上書きは最新 body 優先、pending もディスク予算/LRU に計上、stale/evicted 完了の孤立ファイル削除、書き込み失敗の `.tmp`/`.meta`/`.body` 掃除、`get` の body 読み取り eviction ガード、同期 `clear()` は遅延ディスク索引走査をスキップし、メモリ / dirty / pending-removals を同期クリアしてからライタのディスク削除を待つ（同期契約を維持）、stale in-flight 書き込みは generation で破棄、`load_disk_index` は孤立 `.body` / 残存 `.tmp` / 壊れた `.meta` / 重複 stem / 予算 eviction 済み stem を削除、`flush`/`Drop` で drain、索引ロード後は直接 `put` それ以外は `spawn_blocking`、`cache_stats_async`、`file://` は `spawn_blocking`）と Cookie の合流 `CookieQueue` + Condvar ライタ（キー `(domain,path,name)` 最新 upsert/削除優先、キー間は初回挿入 FIFO、in-flight 分離、pending はソフト上限 4096（警告 1 回で拡張、通常飽和では同期プランにフォールバックせず閉じたワーカーのみ）・ハード上限 16384（最古の非 in-flight を警告付きで破棄、evict 不能なら新規書き込みを破棄し `dropped` カウント）、`Storage::persist_cookies_batch` トランザクション、`document.cookie` は enqueue + 耐久フラッシュ、`Drop` で drain）、TLS コネクタの遅延構築は `spawn_blocking`、非同期経路のディスクキャッシュ読み取り / Cookie hydration / ダウンロード SQLite 処理の `spawn_blocking`（公開同期 API は同期のまま） |
| ストレージ | SQLite（ブックマーク、FTS5 履歴、ダウンロード、Cookie、サイト設定、セッションタブ）と `config.toml` の読み書き・検証。ホットな文は `prepare_cached`（ブックマーク CRUD、履歴削除/件数、ダウンロード CRUD、Cookie clear/purge、`clear_history`/`clear_session`、全消去はトランザクション内の単一 `execute_batch`）、履歴記録とサイト設定永続化はタブごとの順序付き `PersistWriter`（`persist-writer-{tab}`、容量 4096 の非ブロッキング `PersistQueue`（`Mutex<VecDeque>` + `Condvar`）、サイト設定は `(kind, host)` ごと最新値優先・履歴は FIFO、容量超過 / closed / dead 時は enqueue がコマンドを返し `PersistWriter` が同期適用（黙った破棄なし、dropped カウンタ削除）、サイト設定の合流と履歴 FIFO は維持、spawn 失敗時は同期フォールバック、`Drop` でクローズ/join、メモリ内サイトポリシーは即時反映） |
| JavaScript（任意） | `JsEngine` 抽象と `NoopJsEngine`、`js-engine` 機能で QuickJS-ng バックエンド。DOM 操作、`customElements`（define/get/whenDefined/upgrade、lifecycle、observedAttributes、`:defined`）、`template.content`、`DOMParser`（HTML + 最小 XML）、Shadow DOM（open/closed、named/default/fallback スロット、フラットツリー、`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)`、イベント再ターゲット、宣言的 Shadow DOM）、ネイティブセレクタブリッジ、`outerHTML` / 挿入 API、`Attr` / attributes コレクション、`CSS.escape` / `CSS.supports` / `CSSStyleSheet` / `adoptedStyleSheets`、`structuredClone`、`HTMLDialogElement`、フォーム検証サブセット、本文選択・コピー、`fetch`/XHR/モジュール CORS、共有 Cookie、importmap（exact/prefix + scopes）、Observer（`rootMargin` 単位/負値、`ResizeObserver` box、`IntersectionObserver` ルートスクロールポート）、`getComputedStyle` 拡張 + 擬似要素、Canvas 2D 合成（`toDataURL`/`toBlob`/`Path2D`/`getTransform`/`reset`/`createPattern`）、`Range`/`Selection`、`history.state`/`popstate`、`location.replace`/`reload`、`window.open`/`window.reportError`、`crypto.getRandomValues`/`randomUUID`、`URL`/`URLSearchParams`、`TextEncoder`/`TextDecoder`、`Blob`/`FormData`/`Headers`/`Request`/`Response`/`AbortController`、`matchMedia`、`requestIdleCallback`、`MessageChannel` 等を提供。クラシックスクリプトは初回レイアウト前、初期 `defer`/`type=module` は初回レイアウト後、`DOMContentLoaded`/`load`/`readyState`、動的 `<script>`/`<img>`、2 秒仮想 settle、Watchdog（基本予算 + 512B あたり 1ms、上限 8 秒、3 回タイムアウト/OOM で JS 無効化）に対応。子フレームは独立した QuickJS リアルム（既定 4 MiB、`javascript.frame_max_heap_mb` 4〜8 MiB、最大 4 JS フレーム、子プール 16 MiB / タブ合計 256 MiB、ルート上限は動的調整）を持ち、クラシック / 外部 / `defer` / `module` / import map、動的スクリプト、`fetch` / マイクロタスク / タイマー / Observer、CSP / ブロッカー、同一オリジンの `contentWindow` / `contentDocument` / `frame.contentWindow` / `frame.contentDocument` / `parent` / `top` / `frames` / `length` / `frameElement` とリモート DOM プロキシ、`postMessage` / `message`（`targetOrigin` 検証、`source` WindowProxy）、クロスオリジン隔離（`contentDocument === null` / `SecurityError`）、`sandbox` 4 フラグ強制（`allow-scripts` / `allow-same-origin` / `allow-forms` / `allow-top-navigation-by-user-activation`）に対応。CharacterData/Text/Comment/CDATASection/ProcessingInstruction のグローバルとプロトタイプ、CharacterData の data 操作、Text.wholeText/splitText、MutationObserver の characterData/oldValue、配列ベースのスナップショット `NodeList`/`HTMLCollection`（instanceof/item/namedItem/forEach/iterator、live ではない）を実装（パーサは現状 Text/Comment のみ生成し CDATASection/PI ノードは未生成）。CSS keyframes/Web Animations API、contenteditable/popover、手動スロット/`delegatesFocus`/`::part` 等は未対応。web ページから `file:`/`about:` への JS ナビゲーションは拒否し、`pushState`/`replaceState` は同一オリジンのみ許可。デフォルト `allowlist` ではサイト（`file:` は `file://`）単位で許可するまで JS は実行されません |
| ヘッドレス CLI | `--dump-dom`、`--dump-layout`（JSON）、`--headless-render <OUT.png>`、`--window-size`、`--zoom`、`--bench-tabs <N>`（1..=64、既定 `basic.html`）、`--bench-scroll <FRAMES>`（1..=100000、既定 `long.html`）、`--version`、`--help`。ウィンドウやディスプレイなしで動作。`EngineConfig::paint_on_load` は既定 `true`、`--dump-dom` / `--dump-layout` は `false`、`--headless-render` は `false` で読み込み後に 1 回だけラスタライズします。存在しないパス風の入力は Web 検索にフォールバックせず明示エラーを返します |

未対応・スコープ外の代表例: 複数ウィンドウ、WebGL / WebGPU、音声・動画のフルメディアパイプライン（MSE 含む）、ブラウザ拡張 API、Service Worker / WebAssembly / IndexedDB / `crypto.subtle`、開発者ツール、Windows ネイティブ対応、CSS keyframes / animation timeline / Web Animations API、contenteditable / popover、Shadow DOM の手動スロット / `slot.assign` / 実 `delegatesFocus` / `::part` / `exportparts` / シャドウ内 `<link>`・`@import` / `clonable`・`serializable`、完全なフォーム制約検証 / 完全なフレーム / WPT 準拠（フレームの残存制限は下記）。詳細は [docs/01-requirements.md](docs/01-requirements.md) を参照してください。

## 既知の制約

- **WSLg の Wayland バックエンド**: WSLg の RAIL シェルは、Windows ホスト側のウィンドウリサイズや `MoveWindow` に応じた Wayland `configure` イベントを配送しません。この制約は WSLg 側の外部要因です。ブラウザは合成器が返す 0x0 の最大化 `configure` をモニタサイズから補正しますが、ホスト側リサイズの不具合は修正できません。WSLg の Wayland でリサイズ / 最大化が正しく動作しない場合は、X11 で実行してください:

  ```bash
  env -u WAYLAND_DISPLAY DISPLAY=:0 ./target/release/browser https://example.com
  ```

  WSLg の X11 で 4K スケールが二重適用される場合（スケールトラップ）は、`WINIT_X11_SCALE_FACTOR=1` を追加して回避します:

  ```bash
  env -u WAYLAND_DISPLAY DISPLAY=:0 WINIT_X11_SCALE_FACTOR=1 ./target/release/browser https://example.com
  ```

- **Web フォント**: WOFF1・WOFF2（純 Rust の `wuff 0.2.10`）・生の TTF/OTF、および `local()` ソースのエイリアスに対応しています。WOFF2 はヘッダの `totalSfntSize` を展開前に検証し、`memory.web_font_cache_mb`（デフォルト 8 MiB）を超える場合は拒否します。`local()` はフルネーム（name ID 4）と `@font-face` の weight/style 記述子を扱いません。`general.load_web_fonts = false` で無効化できます。システムフォント走査は `SYSTEM_FONT_TEMPLATE` でプロセス全体 1 回だけ行い、各タブは `FontState::load` で遅延 clone します（生きた `FontSystem`/`fontdb::Database` は cosmic-text 0.19 の値所有 DB・タブ単位 Web フォント登録・可変キャッシュのため共有しません）。詳細は [ADR-0005](docs/adr/0005-web-fonts.md) を参照してください。
- **CSS / 描画の制約**: CSS keyframes / animation timeline / Web Animations API は未対応です。Shadow DOM は `:host` / `:host(...)` / `:host-context(...)` / `::slotted(...)` とシャドウ内 `<style>` に対応しますが、`::part` / `exportparts` / シャドウ内 `<link>`・`@import`、手動スロット / 実 `delegatesFocus` / `clonable`・`serializable` は未対応です。ホバーによるスタイル変更は `StyleIndex` キャッシュ + 全再計算で、dirty-subtree の増分スタイリングは行いません（大規模 CSS ページでは数百 ms かかることがあります）。可視タブではホバー変更を 50 ms ティック待ちせず即時ウェイクしますが、ポインタ移動バーストは合流し、計算スタイルが不変ならレイアウト / ペイントを省略します。`StyleDiff` でペイント専用差分を判定し、`LayoutTree::update_styles_paint_only` で再レイアウトせずボックス / テキスト / マーカーのスタイルを更新して旧 / 新視覚境界のタイルだけ無効化します（transform は変換行列で旧/新サブツリー境界を部分無効化、opacity/z-index は変換付きサブツリー境界、背景画像 URL はロード済み画像を再解決して再レイアウトなしで表示。ホバー専用 CSS `background-image: url(...)` は `DocumentImageLoader` が parsed `sheets` + media context を受け取り、`load_backgrounds` が computed style に加えて `background`/`background-image` 宣言（`collect_background_urls`）を `@media` でフィルタして先読みし、`MAX_BACKGROUND_IMAGES` 共有・重複/失敗 URL 除外・CSP・キャンセル・ブロッカー/キャッシュを適用するが、ホバー時の fetch は行わない。`var(--x)` カスタムプロパティ URL とロード後 adopted stylesheet は解決せず、`@container` ルールは無条件に先読みされる（余分な fetch のみ）。sticky/fixed 変換と回転/スキューされたクリップ脱出絶対配置は解決し、変更 html/body キャンバス・非平行移動 transform とクリップ脱出スクロール補償の併用・65,536 box / 深さ 2048 上限超過・境界未解決は全体タイルリセット）。計算スタイルの再利用は `compute_styles_reusing` が等価な `Arc<ComputedStyle>` を共有します。ホバー / 子フレームホバー / lazy 再描画はタイルシードを省略します。Chrome は 7 層レイヤーキャッシュで未変更層を再利用し、合成済み `Arc<DisplayList>` へ変更層のみ `Arc::make_mut` で差し替えます（手動 `Hash` シグネチャ、app は `build_display_list_arc`/`materialized_arc` を使い旧 `Arc` を先に drop、不変状態では Arc 再利用 + 領域作業省略。所有権付き API は削除済みで Arc API のみ（項目 clone なし））。フレームバッファはタブ内プール（最大 4 本 / 64 MiB、単体 256 MiB 上限。64 MiB 超は単体プールとして受け入れ、非表示タブは保持、リサイズで可視 / 非表示とも破棄）で再利用し、サスペンド / 終了で破棄します。子フレーム矩形は `map_child_rect_through_frame` で sticky/fixed 祖先と任意の子レイアウト zoom を解決し、クリップ外の子矩形は `Rect::ZERO` としてタイルを保持します。子選択解除・子フォーカス変更・子コントロール / キーボード / テキスト / ファイル編集は `apply_rect_composition` / `apply_child_rect_composition` で部分無効化します。Cookie の pending はソフト上限 4096 / ハード上限 16384（通常飽和では同期フォールバックせず、ハード上限で最古の非 in-flight を警告付きで破棄）、`PersistWriter` は容量 4096 の非ブロッキングキューで、容量超過 / closed / dead 時は enqueue がコマンドを返し同期適用（黙った破棄なし、dropped カウンタ削除）、HTTP キャッシュの `clear()` は同期です。物理矩形 + 内容シグネチャのオーバーレイ領域キャッシュで変更領域のみ再ラスタライズします。リサイズはフルレイアウト / ラスタライズで、GitHub では約 1 秒かかることがあります。古いジオメトリのフレームは拒否され、合流後のリサイズフレームが届くまでページ領域が一時的に空白になることがあります（旧 `last_frame` は内部的に保持されても、不一致ジオメトリでは提示されません）。インライン SVG には文書 CSS と登録済み Web フォントが渡されず、外部 href 解決も無効です。背景レイヤーは repeat/size/position を共有し、レイヤーごとのロングハンドや `background-clip` / `background-origin` は未対応です。`object-fit` は `object-position` 未対応です。
- **内部スクロールの制約**: `overflow: auto/scroll` コンテナの内部スクロール（縦横）はホイール / トラックパッド、ペイント、ヒットテスト、テキスト選択位置に対応し、ポインタ下のコンテナから祖先コンテナ、ページ / 親フレームへ残差分をチェインします。JS の要素 `scrollTop` / `scrollLeft` / `scrollTo()` / `scrollBy()` / `scroll()` はルート文書と子フレームの内部スクロールオフセットへ接続し、クランプ後の値でレイアウト / display list を更新して内部コンテナの `scroll` イベントを発火します。検索の初期移動と次 / 前移動は一致箇所を含む内部コンテナ（親フレームの内部コンテナを含む）を可視になるよう自動スクロールします。内部スクロールオフセットはタブのスナップショット / セッション保存と履歴の戻る / 進むで保存・復元されます。スクロールバーはオーバーレイ描画（太さ 10 CSS px、つまみ最小 20 px、つまみ長はスクロールポート / コンテンツ比に比例）で、レイアウト領域を消費せずスクロールタイルにも焼き込まれない専用オーバーレイパスで描画します。ルート / 子フレームのページと内部コンテナに対応し、`overflow: auto` は内容が収まれば非表示、`overflow: scroll` は常時表示します。つまみドラッグとトラッククリック（1 ビューポート分ページ移動）に対応し、スクロール時は `scroll` イベントを発火します。内部 / 子フレームスクロール、検索次移動の自動スクロール、子ローカル JS リアルムの要素スクロールは影響コンテナ / フレーム矩形と旧 / 新検索ハイライト矩形のみタイル無効化し、オフスクリーンタイルを保持します（子ローカル JS スクロールはルート CSS transform 下でも写像したルートフレームビューポート矩形で部分無効化。子矩形は `map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決し、クリップ外は `Rect::ZERO` でタイル保持。子ナビゲーション/ロード完了・子フラグメントスクロール・lazy ロード/trim・子/ルートフォーカス変更はルートのレイアウト/検索/ジオメトリが解決する場合に部分無効化し、JS/ルート DOM 変更・未解決ジオメトリ・`repaint_composed` フォールバック・非可逆/未解決 transform・境界未解決時は全体再構築にフォールバック。ルートフォーカスは `pending_focus_generation`/`pending_root_focus_generation`・`recompute_focus_styles`（`:focus` を使う stylesheet がなければ省略、計算スタイル再利用）・`rebuild_layout_after_style_change` + `LayoutTree::visual_diff_rects` で、ペイント専用フォーカスは再レイアウトなし、レイアウト影響フォーカスは有界矩形または structural/canvas/>256 changed boxes/未解決で全体フォールバック）。スクロールバーヒットは O(1) 空スナップショット高速パスとキャッシュ（layout epoch / ページスクロール / 内部スクロール revision / 子フレームの layout・スクロール・ロード・owner）を使い、選択ドラッグのテキストヒットは y ソート `TextHitIndex`（スクロール revision キー、線形走査と同じ tie-break）を使います。制約: CSS のスクロールバースタイル（`scrollbar-color` / `scrollbar-width` / `::-webkit-scrollbar`）非対応、ホバー / アクティブ状態・角丸つまみ・矢印ボタンなし、トラッククリックはつまみジャンプではなく 1 ビューポート分ページ移動、回転 / スキューされたコンテナは軸平行近似、ルートページのスクロールバー表示はページの `max_scroll` に従い `html` / `body` の `overflow: hidden` を参照しません。`overflow: hidden/clip` はスクロール不可です。ページスクロール（ホイール / トラックパッド、JS の `window.scrollTo/scrollBy` と `documentElement` / `body` のスクロールプロパティ、検索自動スクロール、履歴 / フラグメント復元）は文書を対象にした `scroll` イベントを発火し、`window` / `document` のリスナーが観測できます（内部コンテナの `scroll` イベントは非バブル、イベントは合流・回数上限付き）。`Element.scrollIntoView()` は祖先の内部コンテナ・ページ・親フレームのコンテナをスクロールし、`block` / `inline` オプションとクロスフレームのリモートプロキシに対応します。検索の自動スクロールも内部コンテナの `scroll` イベントを発火します。`scrollWidth` / `scrollHeight` はスクロール可能なコンテンツサイズ（`documentElement` / `body` はページのコンテンツサイズ）を返します。
- **フレームの制約**: `<frameset>` / `<frame>` / `<iframe>` のブラウジングコンテキストに対応し、abehiroshi の Shift_JIS フレームページも表示・`target` 遷移できます。ただし `noresize` / `scrolling` は無視、子フレーム内 `<select>` のドロップダウンは未描画、`sandbox` は 4 フラグのみ（`allow-popups` 等は対象外）、`X-Frame-Options: ALLOW-FROM` は無視、`noframes` は常に非表示、子 JS は最大 4 リアルム・タブ JS ヒープ既定無制限（正の上限設定可）でリモート DOM プロキシは必要サーフェスのみ（任意のクロスリアルム変数共有 / イベントリスナー登録 / 共有 `sessionStorage` は未実装）、子遷移はトップレベル履歴を push しない近似です。子フレームの表示リストは `Arc<DisplayList>` で保持し、葉フレームは `DisplayItem::SubList(Arc::clone(...))` で共有、フレームなしルートは display list を move して再利用、非葉フレームは自身のリストを balanced な `DrawFrame` スコープ境界で `SubList` セグメントに分割して項目を move 再利用します（各セグメントと `DrawFrame` は開いている clip / transform / opacity / viewport / sticky / fixed マーカーの balanced なコピーでラップ。最大深さ 1024・展開上限 `min(256 * len + 16_384, 1_000_000)`・正確な出力項目数見積り、リスト末尾の未閉スコープは末尾で閉じる（描画結果不変）、深さ 0 の余剰 pop は balanced 区間間の verbatim バリア、種類不一致のスコープのみ項目単位 clone にフォールバック）。子スクロール / ペイント専用ホバー / 選択 / 子ローカル JS スクロール / 子コントロール・キーボード・テキスト・ファイル編集は入れ子フレーム content matrix・祖先/ルート transform・子ビューポートクリップを通した部分タイル無効化（`map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決。クリップ外の子矩形は `Rect::ZERO` でタイル保持。非可逆/未解決 transform・欠落ジオメトリは全体リセット）、子ナビゲーション / ロード完了・子フラグメントスクロール・lazy ロード / trim・子/ルートフォーカス変更はルートのレイアウト/検索/ジオメトリが解決する場合に部分無効化し、JS / ルート DOM 変更・未解決ジオメトリ・`repaint_composed` フォールバック・非表示タブのフォーカス要求は全体リセットです。詳細は [ADR-0007](docs/adr/0007-lightweight-web-standards-and-frames.md) を参照してください。
- **JavaScript / サイト互換性**: `customElements` / Shadow DOM / `DOMParser`、CORS `fetch`/XHR、共有 Cookie、Canvas 2D 合成、フレームの子 JS リアルム / クロスフレーム API、CharacterData/Text/Comment の基本 API、`TreeWalker` / `NodeIterator`、`setAttributeNS` 系、`elementFromPoint`、要素別 reflected プロパティ、主要イベントコンストラクタ、`Audio` / `Option`、`Intl` シム、`HTMLMediaElement` スタブは実装済みですが、CDATASection/ProcessingInstruction ノードのパース生成、live `NodeList` / `HTMLCollection`、CSS keyframes / Web Animations、contenteditable / popover、手動スロット、動画再生等は未完了・未対応です。Google トップ、FreeBSD、abehiroshi のフレームページ（Shift_JIS のメニュー / 本文 / 背景と `target="right"` 遷移）は良好です。GitHub リポジトリページの SSR は良好ですが、JS 有効時は React のコミット再帰/タイムアウトにより hydration が完了しない場合があります（`reportError` / `customElements` / Shadow DOM の初期ブロッカーは解消済み）。GitHub ホームのヒーローは SSR の `opacity:0` が hydration 前提のため JS なしでは非表示のままです。YouTube はデフォルト Allowlist では静的スケルトンとして劣化表示されます（パニックなし）。JS 有効時は TreeWalker / `setAttributeNS` / 要素別 reflected プロパティ / `Intl` / メディアスタブ / CSP nonce・全ヘッダ / import map / 動的スタイルシートの `load` イベント等の修正により、ホームの実 UI と watch ページのプレイヤー・メタデータ・コメント・関連動画が描画されます（動画再生は未対応のためプレイヤーはエラー表示、watch は 256 MiB 以上を推奨）。blood-lang は静的レイアウトが Chrome に近く、Canvas 2D はレイアウト / ペイントへ合成されますが、JS の React マウントは部分的で、重いエフェクトは Watchdog（3 回タイムアウトで JS 無効化）やヒープ上限に達することがあります。
- **4K ソフトウェア描画**: タイル・オーバーレイ最適化、ホバー時のタイルシード省略、内部スクロールの部分タイル無効化で改善しましたが、CPU 描画のため高解像度ではフレーム全体の再描画コストが支配的です。ヘッドレス単一フレーム描画は起動・パース・レイアウト・ラスタライズ・PNG エンコードを含む静的計測であり、インタラクティブな fps ではありません。ヘッドレスエンジンのスクロール経路を計測する `--bench-scroll 60 --window-size 3840x2160`（80,000 px 高フィクスチャ、`handle_command`/`FrameReady` 経由、IPC/コンポジタ/softbuffer なし、4K scale 1.0）は standalone で p50 **1.116 ms** / p95 1.278 / max 4.085 ms / **896.02 fps**、`scripts/bench.sh` 経由で p50 **1.161 ms** / p95 1.809 / max 7.282 ms / **861.48 fps**（offsets 0.00→5760.00、max_scroll_y 77,840.00、changed_frames 60、frame 3840x2160 = 33,177,600 bytes、tiles frames=60 tile_frames=60 fallback_frames=0、tiles_rendered=706、tiles_seeded=224、tile_hits=15,269、strip_renders=46、engine_total_bytes=134,403,058、frame_pool_buffers=1/frame_pool_bytes=33,177,600）。これはインタラクティブな GUI 4K コンポジタ fps ではなく、GUI 4K コンポジタ fps は未計測です。`--bench-tabs 10`（実 `TabWorker`、共有 `NetClient`、ディスクキャッシュ/ストレージなし、配信フレームは破棄）は各タブ engine total 59,498 bytes（dom 12,586; style 16,798; layout 8,398; display_list 3,143; image 256; js 0; other 18,317; frame_overhead 0）、合計 594,980 bytes、failures 0、ピーク RSS は standalone 67,092,480 bytes（wall 0.10 s）/ bench.sh 経由 64,192,512 bytes（wall 0.11 s）で、これはヘッドレス `TabWorker`/`PageEngine` のエンジンメモリ（winit/softbuffer/ストレージなし、RSS は一時フレーム/スレッドスタック/net runtime を含む）です。10 タブのフル GUI RSS とインタラクティブな GUI 4K コンポジタ fps は未計測です。
- **GUI アイドル CPU / RSS**: macOS arm64（隔離 HOME）でアイドル CPU スピンを修正しました（原因: winit 0.30 macOS の `EventLoopProxy::clone()` が `about_to_wait` ごとに CFRunLoop ソースを生成/登録していたこと。現在はワーカーが単一 `Arc<EventLoopProxy>` を共有し、`next_loop_wake` がアイドル時に `None` → `ControlFlow::Wait`）。最終計測では `about:blank`（約 5 秒）で CPU 0.0/0.0/0.0/0.0 %、RSS 191,344 KiB（約 186.9 MiB）で、残留プロセスはありませんでした。ホスト負荷は約 6.0–8.2（10 コア）でタイミング/RSS はノイズを含みます。RSS の下限は macOS フレームワーク / WindowServer / softbuffer / CoreAnimation が支配的で、アプリヒープは約 30 MiB（フレーム + softbuffer / CGImage のピクセルバッファ）です。
- **ローカルサイトの JS**: デフォルトの `allowlist` ポリシーでは、`file:` ページ（`file://` サイト）を含むサイトの JS は、アドレスバーの JS トグルなどでサイト単位に許可するまで実行されません。

## クイックスタート

### 前提環境

- **Rust**: 1.92 以上（edition 2024。依存クレートの MSRV に合わせています）
- **C コンパイラ**: `rusqlite`（bundled）、`mimalloc`、任意の `rquickjs` のビルドに必要
- **Linux（ビルド）**: `build-essential`（C コンパイラ）と `pkg-config`（推奨）。フォント設定は pure Rust で解析し、ディスプレイライブラリは実行時に動的ロードするため、X11 / Wayland / fontconfig / freetype の開発パッケージは不要です
- **Linux（実行）**: Wayland（`libwayland-client`、`libxkbcommon`）または X11（`libX11`、`libXcursor`、`libXi`、`libXrandr`）とシステムフォント。公式バイナリは Ubuntu 24.04 でビルドするため glibc 2.39 以上が必要です（古いディストリビューションではソースからビルドしてください）
- **macOS**: AppKit / CoreText などのシステムフレームワーク（`winit` のイベントループはメインスレッドで実行）
- **Nix（推奨）**: `flake.nix` は開発シェル（devShell）のみを提供します。パッケージ出力はありません。`direnv allow` または `nix develop` で Rust・`cargo-nextest`・ネイティブライブラリを揃えられます。

### ビルドと GUI 実行

```bash
cargo build -p browser-app            # target/debug/browser
cargo run -p browser-app -- https://example.com
cargo build --release -p browser-app  # target/release/browser
```

リリースバイナリ（`js-engine` 有効）は約 13.87 MB（13,866,688 bytes、SHA-256 `7831e08ae01642f578f28639dec790b8469e0e3a4e3696c40cdc9f873c960699`）です。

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

ヘッドレスモードはウィンドウを初期化せず、ディスク HTTP キャッシュを無効にして実行します。`--dump-dom` / `--dump-layout` は `EngineConfig::paint_on_load = false` で読み込み、`--headless-render` も `false` で読み込んでから PNG 出力時に 1 回だけラスタライズします（通常のタブ / `load_page` は既定 `true` で読み込み時に描画）。存在しないパス風の入力（絶対パス、`./`、`../`、`~/`、ドライブレター付きパスなど）は Web 検索へフォールバックせずエラーを返し、自由文の入力は従来どおり検索クエリとして扱います。

### JavaScript なしのビルド

```bash
cargo build -p browser-app --no-default-features
cargo run -p browser-app --no-default-features -- https://example.com
```

`browser-app` のデフォルト機能 `js-engine` を外すと QuickJS ランタイムをバイナリから完全に除外できます（スクリプトはパースされますが実行されません）。なお `--no-default-features` で無効になるのは JS のみで、`browser-gfx` の SVG サポート（resvg の `text` / `system-fonts` を含む）と WOFF2 デコードは依存クレートのデフォルト機能を通じて有効のままです。

## リリース / ダウンロード

ビルド済みバイナリは [GitHub Releases](https://github.com/hnkNkm/browser/releases) で配布しています。

| ターゲット | ビルド環境 / 備考 |
| --- | --- |
| Linux x86_64 (`x86_64-unknown-linux-gnu`) | Ubuntu 24.04 ビルド（glibc 2.39 以上） |
| Linux aarch64 (`aarch64-unknown-linux-gnu`) | Ubuntu 24.04 arm64 ビルド |
| macOS Apple Silicon (`aarch64-apple-darwin`) | macOS 15 arm64 ランナーでビルド |
| macOS Intel (`x86_64-apple-darwin`) | macOS 15 Intel ランナーでビルド |
| Windows | 未対応（Tier 2・将来対応） |

アーカイブ名は `browser-<version>-<target>.tar.gz` で、中に `browser` 実行ファイルと `LICENSE-MIT` / `LICENSE-APACHE` を含みます。

```bash
VERSION=0.1.0
TARGET=x86_64-unknown-linux-gnu
curl -LO "https://github.com/hnkNkm/browser/releases/download/v${VERSION}/browser-${VERSION}-${TARGET}.tar.gz"
curl -LO "https://github.com/hnkNkm/browser/releases/download/v${VERSION}/SHA256SUMS"
sha256sum -c SHA256SUMS
tar -xzf "browser-${VERSION}-${TARGET}.tar.gz"
./browser --version   # Browser 0.1.0
./browser https://example.com
```

- macOS ではチェックサム検証に `shasum -a 256 -c SHA256SUMS` を使用します。
- macOS のバイナリは署名・公証を行っていません。Gatekeeper により起動がブロックされる場合は `xattr -d com.apple.quarantine ./browser` を実行してください。
- Linux 公式バイナリは glibc 2.39 以上が必要です。Ubuntu 22.04 など古いディストリビューションではソースからビルドしてください。
- リリースは `v*` タグの push（例: `git tag v0.1.0 && git push origin v0.1.0`）または GitHub Actions の `Release` workflow の手動実行（`workflow_dispatch` の既存 `tag` と `publish`）で作成されます。タグのバージョンは `Cargo.toml` の version と一致させてください（ビルド時に `browser --version` で検証します）。`tag` を指定しない手動実行はアーティファクトのみを生成します。

## アーキテクチャ

詳細な設計は [docs/02-architecture.md](docs/02-architecture.md) を参照してください。

- **厳格なクレート DAG**: `browser-common` を最下層とし、純粋クレート（`browser-dom`、`browser-html`、`browser-css`、`browser-layout`、`browser-blocker`）は OS・ネットワーク・ウィンドウに依存しません。その上に `browser-platform` / `browser-storage`、`browser-net` / `browser-gfx` / `browser-js`、`browser-engine` / `browser-ui`、`browser-app` が続きます。依存方向は逆流させません。
- **タブごとのワーカー**: UI スレッド（`winit` + Chrome UI）は `UiToEngine` / `EngineToUi` の mpsc チャネルで、タブごとの `PageEngine` を所有する OS スレッド（`tab-engine-{id}`）と通信します。`PageEngine` は `!Send`（QuickJS を保持）です。
- **描画パイプライン**: フェッチ（ブロッカー → キャッシュ / Cookie → HTTPS-First → `hyper` / `rustls` → 展開）→ HTML パース → CSS カスケード（`@font-face` の取得・登録を含む）→ レイアウト → DisplayList → ラスタライズ → `EngineToUi::FrameReady` → UI スレッドでページとキャッシュ済み Chrome 領域を `softbuffer` の `u32` バッファへ直接合成して提示します。スクロール時はコンテンツ固定タイルキャッシュ（64–256 MiB 適応予算）から差分を組み立て、`sticky` / `fixed` はキャッシュしたオーバーレイ層として合成します。不透明なページフレームは `compose_into_u32_opaque_page` の高速パスを使います。リサイズは app / worker で合流させ、古いジオメトリのフレームは破棄し、非表示タブはレイアウト / ラスタライズを遅延します。ホバー変更はティックに合流させ、計算スタイルが変わらない場合はレイアウト / ペイントを省略します。アイドル時は `ControlFlow::Wait` でポーリングしません。ヘッドレス CLI はウィンドウ処理をバイパスします。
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
| `crates/browser-dom/` / `browser-html/` / `browser-css/` / `browser-layout/` | Arena DOM（ShadowRoot / フラットツリー / スロット / `template.content`）、HTML / 最小 XML パーサ（frameset 挿入モード・宣言的 Shadow DOM を含む）、CSS パーサ / カスケード（`:host` / `:host-context` / `::slotted` スコープ）、レイアウトエンジン（Flex / Grid / sticky・fixed / frameset 2D グリッドを含む） |
| `crates/browser-blocker/` | フィルタパーサ、URL マッチャ、コスメティックルール、組み込みルール |
| `crates/browser-net/` | HTTP / TLS、キャッシュ、CORS、共有 Cookie ジャー、CSP、ダウンロード、`file:` / `about:` / `data:` |
| `crates/browser-gfx/` | DisplayList、ラスタライザ、テキスト、画像デコード / キャッシュ、PNG エンコード、WOFF1 / WOFF2 展開 |
| `crates/browser-js/` | `JsEngine` 抽象、`bootstrap.js` の Web プラットフォームサブセット、任意の QuickJS 実装 |
| `crates/browser-storage/` | SQLite 永続化と `config.toml` |
| `crates/browser-engine/` | タブ単位の `PageEngine`、ワーカー、フォーム、フレームツリー（`frames.rs`）と子 JS リアルム、Web フォント取得、ヘッドレスヘルパー |
| `crates/browser-ui/` | `winit` 非依存の Chrome UI（タブバー、オムニボックス、検索バー、パネル） |
| `crates/browser-app/` | バイナリ `browser`、ウィンドウループ、タブ管理、合成、CLI |
| `docs/` | 日本語の規範仕様 `01`–`09` と `adr/` |
| `scripts/bench.sh` | ホスト負荷・ブロッカー・ヘッドレス描画・バイナリサイズ/SHA・`--bench-tabs 10`・`--bench-scroll 60`（4K）・macOS Aqua GUI アイドル RSS/CPU・Linux xvfb-run の簡易ベンチマーク |
| `.github/workflows/ci.yml` | Linux / macOS でのフォーマット、clippy、テスト、リリースビルド |
| `.github/workflows/release.yml` | `v*` タグ / 手動実行でのクロスプラットフォームリリースビルドと GitHub Release 公開 |

## 開発

CI（`.github/workflows/ci.yml`）と同じ検証コマンドです。

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy --workspace --all-targets --no-default-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
cargo build --release --locked -p browser-app
cargo build --release --locked -p browser-app --no-default-features
scripts/bench.sh
```

補助的な実行例:

```bash
cargo test -p browser-layout
cargo test -p browser-engine --test engine_tests
cargo test -p browser-engine --test frames_tests
cargo test -p browser-engine --features js-engine --test js_tests
cargo doc --workspace --no-deps --open
```

- テストは外部ネットワークに依存せず、ヘッドレスで実行できるよう設計されています。
- `scripts/bench.sh` は `BENCH_FIXTURE=<path>`（ヘッドレス描画）、`BENCH_TALL_FIXTURE=<path>`（スクロール用 80,000 px 高フィクスチャ）、`BENCH_SCROLL_FRAMES=<N>`（既定 60）、`BENCH_SKIP_GUI=1`（GUI 計測省略）で挙動を変更できます。`cargo run -p browser-app -- --bench-tabs <N> [file.html]`（1..=64、既定 `basic.html`）と `--bench-scroll <FRAMES> [file.html]`（1..=100000、既定 `long.html`）はディスプレイなしで実行できます。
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
- [ADR-0001](docs/adr/0001-full-scratch-rust-engine.md) / [ADR-0002](docs/adr/0002-arena-dom-and-tab-suspend.md) / [ADR-0003](docs/adr/0003-rendering-backend.md) / [ADR-0004](docs/adr/0004-javascript-strategy.md) / [ADR-0005](docs/adr/0005-web-fonts.md) / [ADR-0006](docs/adr/0006-web-platform-dom-shadow-cors.md) / [ADR-0007](docs/adr/0007-lightweight-web-standards-and-frames.md) — アーキテクチャ決定記録
- [AGENTS.md](AGENTS.md) — AI コーディングアシスタント向けの実装ガイド

## ライセンス

本プロジェクトは `MIT OR Apache-2.0` のデュアルライセンスです（`Cargo.toml` の `workspace.package.license` に準拠）。ライセンス全文は [LICENSE-MIT](LICENSE-MIT) と [LICENSE-APACHE](LICENSE-APACHE) を参照してください。Copyright (c) 2026 hnk。
