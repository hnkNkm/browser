# 05. インタラクション・フォーム・JavaScript 段階導入設計

実用的なブラウザとして「読むだけ」から「検索・ログイン・操作する」へ進むためのイベント処理・フォーム機能、および JavaScript の段階的導入アーキテクチャを定義する。

---

## 1. ヒットテストとイベントディスパッチ（`browser-engine`）

### 1.1 ヒットテスト（Hit Testing）
マウス移動・クリック座標 `(x, y)`（ビューポート座標 + スクロールオフセット）から対象の `NodeId` を特定する。
- **走査順**: ペイント順（Stacking Context / Display 順）の **完全逆順** で最前面の Fragment から判定する。
- クリップ領域（`overflow: hidden / scroll`）の外側にある子要素はヒットさせない。
- `pointer-events` は継承プロパティ（親の `none` は子にも継承され、子で `auto` を明示すると再有効化）。`pointer-events: none` の要素は透過して背面を判定する。
- フレーム要素に当たった場合は `HitTarget::Node(FrameId, NodeId)` / `HitTarget::Frame(FrameId, NodeId)` へ一般化し、`LayoutTree::frame_local_point(node, viewport_point, scroll)` で親の transform / clip / sticky / fixed を逆変換した子 content box ローカル座標（子ビューポート原点、未ズーム CSS px）を子の `hit_test(local, child.scroll)`（子 `zoom = 1.0`）へ渡す。入れ子フレームは深さ上限 8 まで再帰し、`pointer-events: none` のフレーム要素は子へルーティングしない。子にヒットがなければフレーム要素自体を返す。

- ホイールの残差分は `PageEngine::scroll_targets` が直接ルート子フレームを `doc.parent.unwrap_or(FrameId::ROOT)` で連鎖させるため、子フレームで消費しきれない分がルートページへ到達する。

### 1.2 DOM イベントモデル
イベントは以下の 3 フェーズ（W3C UI Events 準拠）で伝播する：
1. **Capture Phase**: `Document` → 対象ノードの親
2. **Target Phase**: 対象ノード
3. **Bubble Phase**: 対象ノードの親 → `Document`

- Shadow DOM を跨ぐイベントは composed path に従い再ターゲットされる。`composed: true` のイベントはホスト境界を越え、closed root の内部ノードは外部へ露出しない。
- `preventDefault()` が呼ばれなかった場合のみ **Default Action** を実行する：
  - `<a href="...">` クリック: 通常クリックで同一タブ遷移、`Ctrl/Cmd+Click` または中クリックでバックグラウンド新規タブを開く。
  - `<label for="...">` クリック: 対応するフォームコントロールへフォーカス/トグル転送。
  - `<input type="submit">` / `<button type="submit">` クリック、またはテキスト入力中の `Enter`: 所属 `<form>` を送信。
  - ページ本文のマウスドラッグ選択・ハイライト、`Ctrl/Cmd+C` コピー、`Ctrl/Cmd+A` 全選択、`selectionchange`、`getSelection().toString()` / `removeAllRanges()`（フォーム入力内の選択・編集も対応）。コピーは `EngineToUi::CopyText` 経由でシステムクリップボードへ送る。
  - リンク / フォーム送信の `target` 解決: 空 / `_self` は現在フレーム、`_parent` は親（ルートなら自身）、`_top` はルート文書、`_blank` は `OpenNewTab`、名前付きは `FrameTree` の `name` 完全一致（見つからなければ新規タブ）。sandbox 付きフレームの `_top` / `_parent` / 祖先ターゲットは `allow-top-navigation-by-user-activation` + ユーザー操作時のみ許可し、`allow-forms` がなければ送信を拒否する。
  - クロスフレームの `postMessage(message, targetOrigin)` は `targetOrigin` を検証して対象リアルムの `message` イベントへ配信し、`source` に WindowProxy を設定する。同一オリジンの DOM アクセスはリモートプロキシ、クロスオリジンは `SecurityError` / `contentDocument === null` で拒否する。

### 1.3 動的擬似クラスと再描画
- ポインタ移動時に前回の `:hover` チェーンと新しい `:hover` チェーンの差分を検出し、ホバー変更をティックに合流させる。可視タブでは保留中のホバー変更が `next_wake_deadline` をゼロ遅延にし、ワーカーのポインタ移動バースト合流後に適用する（非表示タブは遅延ウェイクのままレイアウト / ラスタライズを遅延する）。
- フォーカス移動時（クリック / `Tab` / `Shift+Tab`、子フォーカス、JS `element.focus()`）に `:focus` / `:focus-visible` を更新する。ルートフォーカスは `pending_focus_generation`/`pending_root_focus_generation`・`recompute_focus_styles`（`:focus` を使う stylesheet がなければ省略、計算スタイル再利用）・`rebuild_layout_after_style_change` + `LayoutTree::visual_diff_rects` で処理し、ペイント専用フォーカスは再レイアウトなし、レイアウト影響フォーカスは有界矩形または structural/canvas/>256 changed boxes/未解決で全体フォールバックする。
- スタイル計算はキャッシュ済み `StyleIndex` を再利用するが、ホバー時の再計算はスタイルツリー全体を再評価する（dirty-subtree の増分スタイリングは未実装）。`compute_styles_reusing` は等価な `Arc<ComputedStyle>` を共有し、`StyleDiff` / `diff_style_trees_with_nodes` が差分を分類する。計算スタイルが不変ならレイアウト/ペイントを省略する。ペイント専用差分は `LayoutTree::update_styles_paint_only` が再レイアウトせずボックス / テキスト / マーカーのスタイルを更新し、旧 / 新視覚境界のタイルだけ無効化してオフスクリーンタイルを保持する。`VisualViewport`（`root(scroll)`/`frame(scroll)`）をペイント専用更新・視覚行列/境界・`frame_content_matrix`・選択矩形・`visual_rect_for_node_rect` に通す。opacity/z-index は変換付きサブツリー境界、transform 変更は祖先/自身の変換行列・transform-origin・内部スクロール変換・クリップ脱出補償で旧/新サブツリー境界を計算して部分無効化し、`box_visual_matrix` は sticky/fixed 変換（実効スクロール反転、フレーム内レイアウトは自ビューポートスクロール）・ローカル空間のクリップ脱出補償・回転/スキューされたクリップ脱出絶対配置を解決、`subtree_visual_bounds` は sticky/fixed 子孫で打ち切らず、防御上限は 65,536 box / 深さ 2048（box tree 最大深さ 1024）。背景画像 URL は `PageImageResolver`/`FrameImageResolver` で再解決して再レイアウトなしで表示する。ホバー専用 CSS `background-image: url(...)` は `DocumentImageLoader` が parsed `sheets` + media context を受け取り、`load_backgrounds` が computed style に加えて `background`/`background-image` 宣言（`collect_background_urls`）を `@media` でフィルタして先読みし、`MAX_BACKGROUND_IMAGES` 共有・重複/失敗 URL 除外・CSP・キャンセル・ブロッカー/キャッシュを適用する（ホバー時の fetch なし。`var(--x)` カスタムプロパティ URL・ロード後 adopted stylesheet は未解決、`@container` ルールは無条件に先読みされ余分な fetch のみ）。変更 html/body キャンバス、非平行移動 transform とクリップ脱出スクロール補償の併用、不正ジオメトリ、上限超過、境界未解決は `Full` へフォールバックし、レイアウト影響差分は全再レイアウトする。hit testing は更新済みボックススタイルを消費する。ホバー / 子ホバー / lazy 再描画は `paint_frame_with_seed(false)` でタイルシードを省略する。選択ドラッグと解除は変換対応の旧 / 新ハイライト矩形（`LayoutTree::selection_visual_rects` / `visual_rect_for_node_rect`）のタイルだけを部分無効化し、境界未解決時は全体リセットする。選択ドラッグのテキスト位置は y ソート済み `TextHitIndex`（スクロール revision キー、線形走査と同じ tie-break）で探索し、スクロールバーヒットは `LayoutTree::scrollbar_snapshot` の O(1) 空高速パスと layout epoch / スクロール revision / 子フレーム状態キーのキャッシュを使う。
- リンクホバー時は `EngineToUi::HoverUrlChanged` と `CursorChanged(Pointer)` を UI へ通知する。
- 子フレームのホバーチェーンは子ごとに保持し、変更を tick へ合流させて子の再スタイル / display list 再構築後に親を再合成する（可視タブでは保留中の子ホバーも即時ウェイクし、ポインタ移動バーストは合流させる）。子ホバーのペイント専用差分は入れ子フレーム content matrix・祖先/ルート transform・子ビューポートクリップを通して旧/新矩形を写像し、部分タイル無効化する（`map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決、クリップ外の子矩形は `Rect::ZERO` でタイル保持しつつ display list を再構築してオーバーレイキャッシュを破棄。非可逆/未解決 transform、欠落ジオメトリは子フレーム全体へフォールバック）。子ホバーで計算スタイルが変わった場合は `apply_child_rect_composition` を通る部分無効化（ルート矩形 + 子変更は `apply_rect_composition` が合流）、安全でない場合は子を再レイアウト / 再構築して親を全体再合成する。子選択クリア・子フォーカス変更・子コントロール / キーボード / テキスト / ファイル編集も部分無効化し、ルート選択のクリア/置換は `apply_rect_composition` で旧/新ルート矩形のみ無効化する。子ローカル JS リアルムの要素スクロールは、ルート CSS transform 下でも写像したルートフレームビューポート矩形で子フレーム矩形だけを部分無効化する。子ナビゲーション/ロード完了（`navigate_child_frame_events`）・子フラグメントスクロール（`navigate_child_fragment`）・lazy ロード/trim（`check_lazy_frames_and_trim` は変更 `FrameId` を返す）・子/ルートフォーカス変更は、ルートのレイアウト/検索/ジオメトリが解決する場合に部分無効化する。JS/ルート DOM 変更、未解決ジオメトリ（ルート選択/display list を含む）、`repaint_composed` フォールバック（placeholder/未ロード子フォーカス解除と子クリック stale-child フォールバック向けに限定）、非表示タブのフォーカス要求は全体リセットする。クリックでフォーカスを子へ移し（`focused_frame`）、親の選択を解除して子の選択をアクティブにする。`FindInPage` はルート→子の文書順に一致を集計して該当フレームを可視化し、ホイールスクロールはポインタ上の子を先にスクロールして余分を親へチェインする。キー入力はフォーカス中フレームへ送る。

---

## 2. HTML フォームとネイティブウィジェット描画

JS が無くても検索・ログイン・コメント投稿・設定変更が実用できるレベルを Milestone 4 までに完備する。

### 2.1 サポート対象要素

| 要素 / type | 状態 (`FormControlState`) | 描画・操作仕様 |
| --- | --- | --- |
| `<input type="text/search/url/email/number">` | `value: String`, `cursor: usize`, `selection: Range<usize>` | 単一行テキスト編集、IME テキスト入力（`winit::Ime` 対応）、カーソル点滅、`placeholder` 表示 |
| `<input type="password">` | 同上 | 表示時のみ `•` でマスク、クリップボードへのコピー禁止 |
| `<input type="checkbox">` | `checked: bool` | クリック / Space でトグル |
| `<input type="radio">` | `checked: bool`, `name: String` | 同一 `<form>` 内の同 `name` グループで排他選択 |
| `<input type="submit/button/reset">` / `<button>` | ラベル | クリック / Enter でフォーム送信・リセット |
| `<input type="hidden">` | `value: String` | 非表示・送信データのみ含める |
| `<textarea>` | `value: String`, `cursor`, `scroll` | 複数行テキスト編集・折返し・縦スクロール |
| `<select>` / `<option>` | `selected_index: usize`, `is_open: bool` | クリック時にドロップダウンオーバーレイを展開して選択（子フレーム内ではオーバーレイを描画しない） |
| `<input type="file">` | `input_type: "file"`, 選択パス | ネイティブファイルピッカーで選択し、multipart ファイルパートとして送信 |

 ### 2.2 フォーム送信（Form Submission）
 - `method="get"`（デフォルト）: 入力値を `application/x-www-form-urlencoded` 形式でエンコードし、`action` URL のクエリ文字列としてナビゲーション。
 - `method="post"`:
   - `enctype="application/x-www-form-urlencoded"`（デフォルト）
   - `enctype="multipart/form-data"`（バウンダリ生成）
   - リクエストボディを `browser-net` へ渡して POST ナビゲーションを実行する。
- JS フォーム API: `HTMLFormElement` の `elements` / `length` / named access、`submit` / `reset` / `requestSubmit` / `checkValidity` / `reportValidity` / `validity`（required / email / url / pattern / number range / customError サブセット）を提供し、`invalid` / `submit` / `reset` イベントを発火する。step / tooLong / tooShort / badInput / radio リスト / 制約検証 API は未対応。
- `<dialog>` は `show` / `showModal` / `close` / Escape と `close` イベント、`returnValue` を提供する。トップレイヤーは UA CSS の `position: absolute` + `z-index` による簡易表現で、`::backdrop` は未対応。

### 2.3 サスペンド時のフォーム状態保持
- タブが自動サスペンドされる際、各フォームコントロールの入力内容（**`type="password"` を除く！セキュリティ上の理由でパスワード値は保持しない**）を `(element_name_or_path, value)` として `TabSnapshot` に退避し、復元時に再適用する。子フレームのフォーム入力はスナップショットに保存せず、フレームの URL / スクロール位置マップ（`TabSnapshot.frames` / `SessionHistoryEntry.frames`、最大 16 件）のみ保存する。

---

## 3. JavaScript 段階的導入アーキテクチャ（`browser-js`）

フルスクラッチブラウザで JS エンジン（JIT 付き V8 相当）までゼロから自作すると数年かかり、さらにメモリ消費が膨れ上がる。本設計では [ADR-0004](./adr/0004-javascript-strategy.md) に基づき、**`JsEngine` トレイトによるプラガブル＆段階的導入**を採用する。

### 3.1 段階的ロードマップ

| ステージ | 実装内容 | 目標メモリ増分 / タブ |
| --- | --- | --- |
| **Stage 0 (M0〜M4)** | `NoopJsEngine`（JS 無効）。`<noscript>` を通常レンダリング。静的・SSR サイトとフォームの完成度を極限まで高める。 | **0 MB** |
| **Stage 1 (M5 前半)** | 超軽量 JS ランタイム（**第一採用: `rquickjs` / QuickJS-ng**、参照カウント GC・空ランタイム < 1 MB・起動 < 1 ms）を `JsEngine` トレイト裏に接続。最小 DOM/Event/Timer/Console バインディングを実装。 | **< 5〜12 MB** |
| **Stage 2 (M5 後半〜v1.0)** | `fetch`, `localStorage`, `history.pushState`, `MutationObserver` 基本, `classList`, `dataset`, `innerHTML`（`browser-html` フラグメントパーサ呼び出し）を拡充し、Tier 3 サイトに対応。 | **< 32 MB（上限キャップ）** |

現状は Stage 0〜2 の主要部分を実装済みです。ES modules / importmap（scopes 含む）、`fetch`/XHR/モジュール CORS、共有 Cookie、`customElements` / `template.content` / `DOMParser`、Shadow DOM（open/closed、スロット、フラットツリー、`:host`/`:host(...)`/`:host-context(...)`/`::slotted(...)`、イベント再ターゲット、宣言的 Shadow DOM）、`CSSStyleSheet` / `adoptedStyleSheets`、Observer、本文選択・コピー、フォーム検証サブセット、Canvas 2D のレイアウト/ペイント合成、子フレームの独立 QuickJS リアルム / クロスフレーム API まで動作します。CharacterData/Text/Comment/CDATASection/ProcessingInstruction のグローバルとプロトタイプ、CharacterData の data 操作、Text.wholeText/splitText、配列ベースのスナップショット `NodeList`/`HTMLCollection`（instanceof/item/namedItem/forEach/iterator、live ではない）を実装しています（パーサは現状 Text/Comment のみ生成し CDATASection/PI ノードは未生成）。CSS keyframes / Web Animations API、contenteditable/popover、手動スロット / `delegatesFocus` / `::part`、WebAssembly / WebGL / Service Worker / IndexedDB / MSE / 動画は未対応（または v1 対象外）です。

### 3.2 `JsEngine` 抽象トレイト

```rust
pub struct JsLimits {
    pub max_heap_bytes: usize,        // デフォルト: 0（無制限。正の値は MiB 上限）
    pub max_execution_ms: u64,        // デフォルト: 2000 ms（+ 512B あたり 1ms、上限 8 秒）
    pub max_call_stack_depth: usize,  // デフォルト: 256（QuickJS スタックは 1 MiB ガード）
}

pub enum JsError {
    Syntax(String),
    Runtime(String),
    Timeout,          // 無限ループ停止
    OutOfMemory,      // ヒープ上限超過
}

pub trait JsEngine: Send {
    fn eval_script(&mut self, source: &str, filename: &str, host: &mut dyn DomHostBridge) -> Result<(), JsError>;
    fn dispatch_event(&mut self, target: NodeId, event: &DomEvent, host: &mut dyn DomHostBridge) -> Result<bool, JsError>;
    fn run_microtasks(&mut self, host: &mut dyn DomHostBridge) -> Result<(), JsError>;
    fn run_due_timers(&mut self, now_ms: u64, host: &mut dyn DomHostBridge) -> Result<(), JsError>;
    fn memory_usage_bytes(&self) -> usize;
    fn trigger_gc(&mut self);
}
```

- ルートの `max_heap_bytes` は `javascript.max_heap_mb`（既定 0 = 無制限、正の値で MiB 上限）、子フレームは `javascript.frame_max_heap_mb`（既定 0 = 無制限、正の値は 4〜8 MiB に clamp）で生成する。QuickJS のコールスタックは 1 MiB をガードとし、2 MiB のテストスレッド / 8 MiB のワーカー・メインスレッドのネイティブスタックを超える前に捕捉可能な `RangeError` を投げる（`JS_UpdateStackTop` を各 JS 実行入口で更新）。子は最大 4 リアルム（`max_frame_js_frames`、プール / ヒープ比でも制限）、子プールは `frame_js_pool_bytes`（既定 16 MiB、`min(16 MiB, total/2)`）。子リアルムが 1 つ以上アクティブな間はルート上限を `total - pool` へ下げ、0 個に戻ると `total` へ復元する。サイト JS 無効・sandbox に `allow-scripts` なし・予算超過の子は静的表示のまま。

### 3.3 `DomHostBridge`（DOM 公開 API の最小実用セット）

DOM ツリー本体は `browser-dom` の Arena に置いたまま、JS 側には軽量な `NodeId` ラッパーハンドルのみを渡す。

- **Document / Node 検索**: `getElementById`, `querySelector`, `querySelectorAll`（`browser-css` のセレクタマッチャを再利用！）, `getElementsByClassName`, `getElementsByTagName`, `getElementsByName`, ネイティブセレクタブリッジ（`matches` / `closest` 等）
- **DOM 構築・変更**: `createElement`, `createTextNode`, `appendChild`, `insertBefore`, `removeChild`, `remove`, `textContent`, `innerHTML`, `outerHTML`, `before` / `after` / `replaceWith` / `append` / `prepend` / `replaceChildren`, `getAttribute`, `setAttribute`, `removeAttribute`, `getAttributeNode` / `removeAttributeNode`, `Attr` / attributes コレクション（`length` / `item` / `namedItem`）, `hasAttributes`, `setAttributeNS` / `getAttributeNS` / `removeAttributeNS` / `hasAttributeNS`, `hasChildNodes`, `isSameNode` / `isEqualNode`, `normalize`, `getRootNode`, `isConnected`, `contains`, `compareDocumentPosition`, `classList`, `style`（インラインスタイル更新）, `DocumentFragment` / `template.content`（`innerHTML` / `append` 等を正しいプロトタイプに所有）, `document.doctype` / `DocumentType`, `document.scrollingElement`, `document.elementFromPoint` / `elementsFromPoint`（レイアウトのヒットテストブリッジ）, `document.createTreeWalker` / `TreeWalker`（whatToShow / filter / currentNode の仕様準拠）、`execCommand` / `queryCommandSupported` 等の互換スタブ
- **文字データ / コレクション / 監視**: `CharacterData` / `Text` / `Comment` / `CDATASection` / `ProcessingInstruction` のグローバルとプロトタイプ、`data` / `length` / `appendData` / `deleteData` / `insertData` / `replaceData` / `substringData`、`Text.wholeText` / `splitText`、配列ベースのスナップショット `NodeList` / `HTMLCollection`（`instanceof` / `item` / `namedItem` / `forEach` / iterator、live ではない）、`MutationObserver` の `characterData` / `characterDataOldValue`（パーサは現状 Text/Comment のみ生成し CDATASection/PI ノードは未生成）
- **Custom Elements / Shadow DOM**: `customElements.define` / `get` / `whenDefined` / `upgrade`、lifecycle callback、`observedAttributes`、`:defined`、`attachShadow`（open/closed）、`ShadowRoot` API、named/default/fallback スロット、`assignedNodes` / `assignedElements` / `slotchange`、宣言的 Shadow DOM（`<template shadowrootmode>`）
- **イベント**: `addEventListener`, `removeEventListener`, `preventDefault`, `stopPropagation`、`Event` / `CustomEvent` / `UIEvent` / `MouseEvent` / `KeyboardEvent` / `FocusEvent` / `PointerEvent` / `WheelEvent` / `InputEvent` / `ClipboardEvent` / `DragEvent` / `TouchEvent` / `AnimationEvent` / `TransitionEvent` / `SubmitEvent` / `PopStateEvent` / `HashChangeEvent` / `StorageEvent` / `BeforeUnloadEvent` / `PageTransitionEvent` / `MediaQueryListEvent` / `SecurityPolicyViolationEvent` / `ErrorEvent` / `PromiseRejectionEvent`、composed path / Shadow DOM 再ターゲット、`selectionchange`、`popstate`、`invalid` / `close`
- **Window / Web APIs**: `setTimeout`, `clearTimeout`, `setInterval`, `clearInterval`, `requestAnimationFrame`, `requestIdleCallback`, `fetch`（`browser-net` 経由、CORS、バイナリ対応。ルート文書 QuickJS では `Response.body` の `ReadableStream`・チャンク配送・`AbortController` キャンセルに対応）・`XMLHttpRequest`、`URL` / `URLSearchParams`、`TextEncoder` / `TextDecoder`（`{stream:true}` の分割 UTF-8 対応）、`Blob` / `FormData` / `Headers` / `Request` / `Response`（`body` / `clone` / `bodyUsed`） / `ReadableStream` / `AbortController`、`crypto`（`getRandomValues` / `randomUUID`）、`matchMedia`、`MessageChannel`、`performance`（timing/mark/measure）、`location`（`replace` / `reload`）、`history.state` / `popstate` / `pushState` / `replaceState`、`window.open`（新規タブ要求）、`window.reportError`、`localStorage` / `sessionStorage`、`document.cookie`（`NetClient` と共有、HttpOnly 除外、非セッション Cookie を SQLite 永続化）、`console.log/warn/error`（`console.error` はフォーマット対応）、`structuredClone`、`CSS.escape` / `CSS.supports`、`document.styleSheets` / `CSSStyleSheet` / `adoptedStyleSheets`、`Window` コンストラクタ / `window instanceof Window`、`Audio` / `Option` コンストラクタ、`HTMLMediaElement` / `HTMLAudioElement` / `HTMLVideoElement`（macOS AVFoundation による Phase 1 汎用 `<video>`/`<audio>` 再生。`canPlayType` は MP4/H.264/AAC/HLS/MP3 のみ、`MediaSource` / `SourceBuffer` は未定義。ADR-0009）、`HTMLAnchorElement` / `HTMLAreaElement` の URL 分解プロパティ（`protocol` / `host` / `hostname` / `port` / `pathname` / `search` / `hash` / `origin`）、最小 `Intl` シム（`NumberFormat` / `DateTimeFormat` / `Segmenter` / `supportedLocalesOf`）、`PerformanceObserver` 互換スタブ（`observe` / `disconnect` / `takeRecords`）、`performance.measure` の暗黙 `navigationStart`（0 ms）対応
- **DOM ジオメトリ / 選択**: `DOMRect`、`getBoundingClientRect`、`getClientRects`、`offset*` / `client*` / `scroll*`、`scrollIntoView`、`scrollX` / `scrollY`、`scrollTo` / `scrollBy`、`getComputedStyle`（拡張プロパティ、`::before` / `::after`）、`Range` / `Selection`、本文選択・コピー（`getSelection().toString()` / `removeAllRanges()` とエンジン選択の連携）、`createNodeIterator` / `NodeFilter`
- **Observer / Canvas**: `MutationObserver`、`ResizeObserver`（`box` オプション: content-box / border-box / device-pixel-content-box）、`IntersectionObserver`（`rootMargin` の px / % / 負値、ルートスクロールポート）、Canvas 2D（レイアウト/ペイントへ合成、`toDataURL` / `toBlob` / `Path2D` / `getTransform` / `reset` / `createPattern`、簡易ビットマップ文字、WebGL なし）
- **コンストラクタ**: `HTML*Element` / `SVGElement` / `MathMLElement` / `Attr` / `DocumentType` / `ShadowRoot` / `Path2D` / `CSSStyleSheet` 等。要素固有の reflected プロパティ（`async` / `defer` / `src` / `href` / `as` / `type` 等）は `HTMLElement.prototype` ではなく各 `HTML*Element.prototype` に定義する。
- **クロスフレーム API（Phase 3）**: `js_host.rs` の `JsHost` / `HostWorld` と `quickjs.rs` の `frameOp` ネイティブ関数、`bootstrap.js` の `frameCall` / `frame_op` ブリッジがフレーム文脈の操作を処理する。同一オリジンに限り `iframe.contentWindow` / `contentDocument`、`frame.contentWindow` / `contentDocument`、`window.parent` / `top` / `frames` / `length` / `frameElement`、`document.defaultView` を提供する。同一オリジンのリモート DOM は `remoteNode` / `makeRemoteDocument` / `makeRemoteElement` プロキシで、文書クエリ（`getElementById` / `querySelector` / `querySelectorAll` / `getElementsBy*`）、`body` / `documentElement` / `head` / `title` / `textContent` / `innerHTML` / 属性 / 生成（`createElement` / `createTextNode` / `createComment` / `createDocumentFragment`）/ 挿入・削除 / `children` / `parentNode` / `style` / `classList` / `dataset` / `getBoundingClientRect` 等の必要サーフェスを扱う。クロスオリジンは `contentDocument === null`、`contentWindow.document` / `location.href` / 子の `parent.document` は `SecurityError`。`postMessage` / `message` は `targetOrigin` を検証し、`source` に WindowProxy を設定する。リモートプロキシは必要サーフェスのみで、任意のクロスリアルムグローバル変数共有、クロスリアルムのイベントリスナー登録、リアルム間で共有される `sessionStorage` は未実装（リモートプロキシの `addEventListener` は no-op）。子フレームの `location` / タイトル / ナビゲーション / Canvas / 動的ネストフレームは親のフレームツリーへ反映される。

- **ネイティブフォーカス / キーコード / 履歴 / WAAPI**: クリック・Tab によるフォーカス変更で `blur` / `focusout` / `focus` / `focusin` を JS へ発火し、JS `focus()` は以前の activeElement を blur してから新しい要素を focus する。ネイティブ `KeyboardEvent` は `keyCode` / `which` を設定する。`trustedTypes.createPolicy` は Chrome 同様に重複名を許可する。`iframe.contentWindow.history.pushState` / `replaceState` を `window.history` に bind した場合はルート履歴を更新する。最小不活性 Web Animations（`Animation` / `KeyframeEffect` / `document.timeline` / `Element.animate`）を提供する。

### 3.4 スクリプト制御・省リソース保護
- **ブロッカー連携**: `<script src="...">` は `browser-blocker` により広告・トラッカースクリプトが事前遮断されるため、JS エンジンが不要な重スクリプトを実行すること自体を防ぐ。
- **サイト単位 JS トグル（デフォルト `allowlist` モード）**:
  - 初期ポリシーは `javascript.mode = "allowlist"`（デフォルト OFF・`<noscript>` 表示・アドレスバーの `[JS]` バッジ 1 クリックでそのホストを恒久許可）とする。これにより、日常閲覧の大多数を占める記事・ドキュメントサイトで JS VM 自体を起動せず、起動時間・CPU・メモリ消費を極限まで抑えられる。
  - 設定ファイル `config.toml` で `"enabled"`（全サイトデフォルト ON・サイト単位で OFF 可能）や `"disabled"` へ変更可能とする。
- **Watchdog（暴走防御）**: スクリプト実行が `max_execution_ms`（既定 2000 ms）を超えるかヒープが明示的な `max_heap_bytes` 上限（既定 0 = 無制限）に達したら安全に中断し、タブをフリーズさせない。`max_execution_ms` は小規模スクリプトの基本予算とし、大きなスクリプト/モジュールにはソースサイズに比例した追加予算（512 バイトあたり 1 ms、上限 8 秒）を与える（YouTube の 1.26 MB バンドル対策）。単発のタイムアウトでは VM を破棄せず残りのスクリプトと `DOMContentLoaded`/`load` を継続し、同一ロードで 3 回タイムアウトした場合に JS を無効化する。ヒープ上限超過（OOM）時は即座に無効化する。さらにヒープ使用量が現行上限の 85% に達した場合は GC を試み、なお超える場合はそのロードの JS を停止して描画済み DOM を保持する（重量級 SPA が OOM でタブ全体を使用不能にしないための劣化）。既定は 256 MiB（YouTube watch のサムネイル水和に必要。128 MiB ではヒープ圧力ガードで JS が停止しサムネイルが割り当てられない）。`config.toml` の `javascript.max_heap_mb` / `max_execution_ms` で調整できる。ヒープ圧力等で JS を停止した後も、キュー済みの動的画像・スタイルシートは JS なしで読み込み・レイアウト更新される。ブートストラップ API の初期化中のみ最低 8 MiB のヒープを許可し、完了後に設定された `max_heap_bytes` を適用する。QuickJS のウォッチドッグは 1 ms を超える OS スケジューリング停止をプリエンプションとして実行時間から差し引き（`WATCHDOG_PREEMPTION_GRACE = 1 ms`）、ホストブリッジ呼び出しの時間も差し引く。子フレームは自文書のタイムアウト回数を持ち、3 回タイムアウトまたは OOM でその子リアルムのみ無効化してルート JS と他フレームを継続する。子 JS の 1 tick あたり実行は 16 ms で打ち切る。
- **sandbox / オリジン**: 子フレームの QuickJS リアルムは `sandbox` に `ALLOW_SCRIPTS` がない場合生成しない。`ALLOW_SAME_ORIGIN` がない場合は opaque origin とし、親 DOM アクセス・同一オリジンストレージ（`localStorage` / `sessionStorage`）・`document.cookie` を拒否する。`ALLOW_FORMS` がなければ子フォーム送信を拒否し、`ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION` がなければ `_top` / `_parent` / 祖先ターゲット遷移をユーザー操作時のみに制限する。`allow-scripts` + `allow-same-origin` の併用は仕様どおり許可するがサンドボックスを実質無効化し得る。
- **サスペンド時の完全破棄**: タブサスペンド時に `JsEngine` インスタンスを丸ごと `drop()` し、タイマー・クロージャ・JS ヒープを 100% 解放する。
- **ヘッドレス**: ヘッドレス実行では 2 秒の仮想 settle を実行してから結果を取得する。

### 3.5 スクリプト読み込みとモジュール
- クラシックスクリプトは初回レイアウト前に実行し、初期 `defer` スクリプトと `type="module"` スクリプトは初回レイアウト後に実行する。`DOMContentLoaded` / `load` / `readyState` を発火・更新し、動的 `<script>` / `<img>` / `<link rel="stylesheet">` の追加・接続後の `script.src` 設定にも対応する。動的スタイルシートは CSP・ブロッカー・32 件/ターンの予算を適用し、同一 href の重複取得を避け、読み込み後に `load`（失敗時は `error`）イベントを発火する。CSP は複数の `Content-Security-Policy` ヘッダとカンマ区切りの全ポリシーを適用し、インラインスクリプトの nonce / sha256 / sha384 / sha512 照合と `'unsafe-inline'` の nonce/hash 優先規則を実装する。`<noscript>` はスクリプト有効時は UA スタイルで非表示、無効時はフォールバック内容を表示する（ルート・子フレーム共通）。
- ES modules と importmap（exact/prefix + scopes、URL 類似 specifier を referrer で解決してから map を引く）に対応する。`fetch` / XHR / モジュール取得は CORS（プリフライト、credentials、リダイレクト、公開ヘッダ、opaque no-cors）で処理し、`browser-net` の単一 Cookie ジャーを `document.cookie` と共有する。CORS レスポンスは共有 HTTP キャッシュをバイパスする。
- スクリプト読み込み・実行の失敗やタイムアウトは残りのスクリプトとライフサイクルイベントを継続できる範囲でフォールバックし、同一ロードで 3 回のタイムアウトまたは OOM で JS を無効化する。
- **制約**: CharacterData/Text/Comment/CDATASection/ProcessingInstruction のグローバル/プロトタイプと Text/Comment データ操作は実装済み（パーサは CDATASection/PI ノードを未生成）、`NodeList` / `HTMLCollection` は live ではないスナップショット。CSS keyframes / animation timeline / 実 Web Animations 描画（不活性 `Animation` / `KeyframeEffect` スタブのみ）、contenteditable / popover、手動スロット / `slot.assign` / 実 `delegatesFocus` / `::part` / `exportparts` / シャドウ内 `<link>`・`@import` / `clonable`・`serializable`、WebAssembly / WebGL / Service Worker / IndexedDB / SABR デマルチプレクサ等は未対応または v1 対象外。汎用 `<video>`/`<audio>` は macOS AVFoundation で Phase 1 実装済み（ADR-0009）、MSE H.264/AAC `MediaSource`/`SourceBuffer` は Phase 2b で実装済み（ADR-0010）。子フレームの動的 `<link rel="stylesheet">` は現状ルート文書のみ処理し、子の `load`/`error` イベントは発火しない。`Intl` は最小シムでロケール・通貨等の完全な整形は行わない。フレームは ADR-0007 の範囲で実装済みだが、リモート DOM プロキシは必要サーフェスのみ、子フレーム内 `<select>` オーバーレイ / フレーム内スクロールバーは未描画、sandbox は 4 フラグのみ、子遷移はトップレベル履歴を push しない近似。実サイトでは Google トップ、FreeBSD、abehiroshi の frameset ページ（Shift_JIS の左右フレームと `target="right"` 遷移）の表示は良好。GitHub は SSR が良好だが JS 有効時は React のコミット再帰/タイムアウトで hydration が完了しない場合がある。YouTube はデフォルト Allowlist では静的スケルトン（パニックなし）、JS 有効時は TreeWalker / setAttributeNS / reflected プロパティ / Intl 等の修正により home の実 UI・watch のプレイヤー/メタデータ/コメント/関連動画が描画される（YouTube の MSE H.264/AAC 再生は Phase 2b で対応、SABR 固有の残ギャップは `docs/09` §6.14/§6.15 参照）。watch は既定無制限ヒープ（`max_heap_mb = 0`）で描画され、正の明示上限時のみヒープ圧力ガードが働く。blood-lang は Canvas 2D が合成されるが重いエフェクトが Watchdog に達する。

> **Phase 2b 更新（ADR-0010）**: 下記 §3.5 の「MSE は未対応」は Phase 2b で解消済み。macOS では H.264/AAC fMP4 の `MediaSource`/`SourceBuffer` が動作する（§3.7）。YouTube の MSE/SABR 再生はコーデック交渉・API 面では対応したが、実サイトでの完全再生は残ギャップによる（§6.14 参照）。

### 3.6 ストリーミング `fetch` / `ReadableStream`（Phase 2 前半）
- ルート文書の QuickJS では `fetch()` が `browser-net` のストリーミング経路（`NetClient::start_stream`）を使い、レスポンスヘッダ到着時に Promise を解決して本文を `Response.body` の `ReadableStream` へチャンク単位で配送する。`getReader()` の `read()` は `{value, done}` の Promise を返し、`cancel()` / `releaseLock()` / `closed`、`ReadableStream` コンストラクタと `tee()`、`Response.clone()` / `bodyUsed`、`arrayBuffer()` / `bytes()` / `text()` / `json()` / `blob()`、`TextDecoder.decode(..., {stream:true})` に対応する。`AbortController.signal` の abort はヘッダ前後の保留読み取りを `AbortError` で reject し、ネットワークタスクをキャンセルする。
- ネットワークはブロッカー・Cookie・HTTPS-First・リダイレクト・CORS プリフライト/検証・`max_response_bytes` / `max_decompressed_bytes` を既存経路と共有し、gzip/x-gzip/deflate/br を専用デコーダスレッドで逐次展開する。バックプレッシャは初期 4 チャンク + JS の `pull()` ごとに 1 permit で、キャンセルは `StreamControl` / ページの `CancellationToken` / `ActiveStream` の `Drop`（ナビゲーション・サスペンド・クローズ・クラッシュ復旧）で伝播する。
- イベントループ: ネットワークコールバックは `StreamQueue` にイベントを積み、合流させた `UiToEngine::StreamWake` でタブワーカーを起こす。ワーカーは `PageEngine::pump_stream_events()` で QuickJS のフックへ配送し、microtask/timer を回して `await` を進める。`fetch()` はストリーミング非対応ホスト（子フレーム・MockHost・非 JS）では従来のブロッキング経路にフォールバックする。
- 制限: 本経路はルート文書の QuickJS のみ。子フレームはブロッキング `fetch` のまま、`ReadableStream` は default reader のみ（BYOB なし）、リクエスト本文のストリーミング送信・GC 連動の自動キャンセル・共有 HTTP キャッシュ経由のストリーミングは未対応。詳細は `docs/09` §6.13。`MediaSource` / `SourceBuffer` / MSE は §3.7（Phase 2b, ADR-0010）で実装済み。

### 3.7 Media Source Extensions（Phase 2b, ADR-0010）
- macOS の AVFoundation 上で H.264/AAC の fragmented MP4（`ftyp`/`moov` init + `moof`/`mdat` セグメント）を再生できる。`browser-engine/src/mse.rs` が `MediaSource`/`SourceBuffer` 状態とストリーミング fMP4 パーサを所有し、`browser-common::media` の `MediaCommand::{MseLoad, MseInit, MseAppend, MseEnd, MseRemove}` でメインスレッドの `MediaService` に渡す。`MediaService` はループバック HTTP（`127.0.0.1:0`）で HLS プレイリスト（単一ストリームまたは video+audio master）を配信し、AVPlayer が再生する。
- JS API: `MediaSource` コンストラクタと静的 `isTypeSupported(type)`（`video/mp4` の `avc1.*`/`avc3.*`、`audio/mp4` の `mp4a.40.*`、および H.264+AAC の combined MIME のみ `true`。WebM/VP9/AV1/Opus/未知コーデック/パラメータなしは `false`）、`addSourceBuffer`（未対応・ロール重複は `NotSupportedError`）、`removeSourceBuffer`、`endOfStream(error?)`、`duration`、`readyState`、`sourceBuffers`/`activeSourceBuffers`、`sourceopen`/`sourceended`/`sourceclose`（webkit 接頭辞イベントも発火）。`URL.createObjectURL(mediaSource)` は `blob:` URL を返し、`video.src = blobUrl` で既存メディア要素状態機械に接続する。
- `SourceBuffer`: `appendBuffer(ArrayBuffer|TypedArray|DataView)`（任意チャンク分割対応、バイト列は Rust にコピー、`updating` 中は `InvalidStateError`、上限超過は `QuotaExceededError`）、`abort`、`remove(start, end)`（`end = Infinity` 許可、セグメント単位）、`changeType`、`updating`、`mode`（`segments`/`sequence`）、`buffered` TimeRanges、`timestampOffset`、`appendWindowStart`/`appendWindowEnd`、`type`、`updateend`/`error`/`abort`。`sequence` は `tfdt` を連続タイムラインへ書換え、`timestampOffset` は `tfdt` に加算、appendWindow は完全に窓外のセグメントを破棄する。
- イベントは `PageEngine::flush_media()` のラウンド内で `JsEngine::mse_event` → `__browser_mse_event` 経由で配送し、リスナー内の追加 `appendBuffer`/`play()` を同一 flush で再処理する（上限 32 ラウンド）。`next_wake_deadline` / `has_pending_js_work` は未処理 MSE 作業を考慮する。
- 制限（偽装しない）: WebM/VP9/AV1/Opus/Ogg、DRM、複数 video/audio SourceBuffer（ロール重複は `NotSupportedError`）、部分 appendWindow トリム、厳密な部分 remove、子フレーム内 MSE は非対応。muxed フラグメントのタイムラインは映像トラック基準。詳細は [ADR-0010](./adr/0010-mse-media-source.md) と `docs/09` §6.14。
