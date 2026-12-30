# ADR-0006: Web プラットフォームサブセット（Arena DOM / Shadow DOM / CORS / Cookie / Canvas / 選択）

- **ステータス**: Accepted（iframe ブラウジングコンテキストは [ADR-0007](./0007-lightweight-web-standards-and-frames.md) で実装済み）
- **日付**: 2026-12-27

## コンテキスト

軽量・省メモリ・単一バイナリという制約の下で、GitHub・blood-lang・FreeBSD ドキュメント等の実サイトを扱うには、DOM/HTML の基本 API に加えて以下が必要になった。

- `customElements` / `template.content` / `DOMParser` などのコンポーネント基盤
- Shadow DOM（open/closed、スロット、イベント再ターゲット、`<template shadowrootmode>`）
- `fetch` / XHR / ES module のクロスオリジン CORS と、ネットワーク・スクリプト間で共有される Cookie
- Canvas 2D のレイアウト / ペイント合成
- ページ本文の選択・コピー、フォーム検証サブセット、ダイアログ等の実用 UI API

フルスクラッチ方針（[ADR-0001](./0001-full-scratch-rust-engine.md)）と禁止クレート方針を維持しつつ、既存の Arena DOM・ネイティブブリッジ・`browser-net` を拡張する形で実装する。

## 決定

1. **DOM / Shadow DOM は Arena DOM のフラットツリー拡張として実装する**
   - `browser-dom` に `DocumentFragment` / `template.content`、`ShadowRoot`、スロット割り当て（named/default/fallback、`assigned_nodes` / `assigned_slot`）、ホスト・スロットを跨ぐ継承、`tree_root` / イベント composed path の再ターゲット（closed root の秘匿を含む）を追加する。
   - `browser-html` のツリービルダーは `<template shadowrootmode="open|closed">` を文書順・内側から外側へ確定し、テンプレート要素を除去する。HTML フラグメント / 文書パースは既存の深さ・ノード数上限を共有する。
   - `browser-css` は `:host` / `:host(...)` / `:host-context(...)` / `::slotted(...)` とスコープ付きカスケード（`build_shadow_stylesheets`、シャドウ内 `<style>`）を扱う。文書スタイルはシャドウツリーへ漏らさない。
   - `browser-js` の `bootstrap.js` と `DomHostBridge` は `customElements`（`define` / `get` / `whenDefined` / `upgrade`、lifecycle、`observedAttributes`、`:defined`）、`DOMParser`（HTML と最小 XML、不正時は `parsererror`）、`document.implementation.createHTMLDocument`、ネイティブセレクタブリッジ、`Attr` / attributes、`CSS.escape` / `CSS.supports`、`CSSStyleSheet` / `adoptedStyleSheets` を提供する。
2. **Web API は JS ブートストラップ + ネイティブブリッジで段階的に提供する**
   - 選択・コピーはエンジン所有のテキスト選択（`TextSelection` / `TextPosition`）と表示リストのハイライト、`EngineToUi::CopyText` 経由のシステムクリップボード連携で実装する。`getSelection().toString()` / `removeAllRanges()` と `selectionchange` をエンジン選択へ接続する。
   - フォームは `HTMLFormElement` の `elements` / `length` / named access / `submit` / `reset` / `requestSubmit` / `checkValidity` / `reportValidity`、および `validity` サブセット（required / email / url / pattern / number range / customError）を JS 側で提供し、実際の送信・リセットは既存のエンジンフォーム処理へ委譲する。`<dialog>` の show/showModal/close/Escape/close イベントは簡易トップレイヤー（UA CSS の `position:absolute` + `z-index`）として提供する。
   - 履歴は `history.state` を `SessionHistoryEntry` に保存し、`popstate` を復元時に発火する。`location.replace` / `reload`、`window.open`（新規タブ要求）、`window.reportError` / `ErrorEvent` / `PromiseRejectionEvent` と null/object エラー診断を追加する。
   - オブザーバは `rootMargin` の px/%/負値と 1–4 値展開、`ResizeObserver` の `box` オプション（content-box / border-box / device-pixel-content-box）、`IntersectionObserver` のルートスクロールポートを扱う。`getComputedStyle` は拡張プロパティと `::before` / `::after` を返す。
3. **CORS と Cookie は `browser-net` に集約する**
   - `FetchRequest::cors: Option<CorsRequest>` で `CorsMode`（Cors / NoCors / SameOrigin）と `CredentialsMode`（Omit / SameOrigin / Include）を指定する。`browser-net/src/cors.rs` が単純リクエスト判定、プリフライト（ACAO / ACAC / ACAM / ACAH / Max-Age）、リダイレクト各ホップの検証、公開ヘッダフィルタ、opaque no-cors を担当し、プリフライトキャッシュを `NetClient` 内に有界保持する。
   - モジュール取得も同じ CORS 経路へ統一し、`fetch` / XHR の same-origin 制限を撤廃する。CORS レスポンスは現時点では共有 HTTP キャッシュをバイパスする（Origin / 資格情報別キャッシュは将来課題）。
   - Cookie は `NetClient` の単一ジャーをネットワークと `document.cookie` で共有する。`document.cookie` は `HttpOnly` を除外し、非セッション Cookie を SQLite へ永続化、`SameSite=None` は `Secure` 必須とする。セッション Cookie はメモリのみ、公開サフィックスリストは限定的である。
4. **Canvas 2D は置換リーフとして合成する**
   - `<canvas>` を `img` / `svg` と同じ置換リーフとして扱い、既定 300×150、属性サイズと CSS サイズをレイアウトへ反映する。JS のピクセルバッファはブリッジ経由で `ImageId` にコミットし、DisplayList の `DrawImage` として通常のクリップ / 変換 / 不透明度の下で描画する。
   - `toDataURL` / `toBlob` は `browser-gfx::encode_rgba_png`（64 MiB / 16,384 px 上限）を使う。`Path2D`、`getTransform` / `reset`、`createPattern` を追加する。WebGL / OffscreenCanvas は対象外とする。
5. **明示的な延期・対象外**
   - CSS keyframes / animation timeline / Web Animations API、contenteditable / popover、手動スロット割り当て / `slot.assign` / 実 `delegatesFocus` / `::part` / `exportparts` / シャドウ `<link>`・`@import` / `clonable`・`serializable`、完全なフォーム検証（step / tooLong / tooShort / badInput / radio リスト / 制約検証 API）、WebAssembly / WebGL / WebGPU / WebRTC / メディア・MSE / Service Worker / IndexedDB / Web Push / `crypto.subtle` / 拡張機能 / 開発者ツールは延期または v1 対象外とする。WPT 完全準拠は目標にしない。
   - 本 ADR で延期した iframe のブラウジングコンテキストは、その後 [ADR-0007](./0007-lightweight-web-standards-and-frames.md)（Accepted / 実装済み）で frameset / frame / iframe の Phase 1〜3 を実装した。残存制限（sandbox 4 フラグ、子 select オーバーレイ / フレーム内スクロールバー未描画、joint session history 近似、リモート DOM プロキシの範囲など）は ADR-0007 §5 を参照。

## 結果・トレードオフ

- **利点**: 既存の Arena DOM と `browser-net` の上に、実サイトで必要なコンポーネント / Shadow DOM / CORS / Cookie / Canvas / 選択を段階的に追加できる。フルスクラッチ方針と単一バイナリを維持し、失敗時は従来どおり静的表示へ劣化する。
- **欠点・リスク**: Shadow DOM とカスケードの組み合わせは複雑で、手動スロットや `::part` 等の未実装 API により一部コンポーネントが動作しない。CORS のキャッシュ / Vary 対応と公開サフィックスリストは限定的である。Canvas のテキストは簡易ビットマップ近似で、重い JS / Canvas ページは Watchdog（3 回タイムアウトで JS 無効化）や 32 MB ヒープ上限に達し得る。CharacterData/Text/Comment/CDATASection/ProcessingInstruction のグローバル/プロトタイプと Text/Comment データ操作、スナップショット `NodeList`/`HTMLCollection` は実装済みだが、パーサは CDATASection/PI ノードを生成せず、コレクションは live ではない。
- **検証**: `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings`、`cargo test --workspace --all-features`、`--no-default-features`、リリースビルド、およびローカル / 実サイトのヘッドレス QA で確認する。当時のリリースバイナリは約 15.4 MB（ADR-0007 実装後の現行は 15,947,072 bytes / 約 15.9 MB）。
