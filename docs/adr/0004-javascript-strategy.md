# ADR-0004: JavaScript 対応の段階的戦略（No-JS ファースト + プラガブル軽量ランタイム）

- **ステータス**: Accepted
- **日付**: 2026-12-26

## コンテキスト

フルスクラッチの軽量ブラウザにおいて JavaScript をどう扱うかは、開発期間・メモリ消費・実用範囲を決定づける最大の分岐点である。

候補の比較：
1. **JS エンジンも完全自作**: 学習価値は高いが、ES2020+ 互換に到達するまで数人年かかり、実用ブラウザとしてのリリースが大幅に遅延する。
2. **V8 / SpiderMonkey を組込み**: 互換性は最高だが、エンジン単体で数十〜数百 MB のメモリ・巨大バイナリ・複雑なビルド（C++/Python/GN）を伴い、「Chromium を避ける軽量ブラウザ」という目的に反する。
3. **JS を完全に非対応とする**: 最軽量だが、現代 Web サイトの一部でメニュー開閉や検索候補すら動かず「一般的なブラウザとしての最低限の実用」に届かない場面が出る。
4. **No-JS ファースト + `JsEngine` トレイト経由で軽量 JS ランタイムを段階導入（採用案）**

## 決定

1. **Milestone 0〜4 は `NoopJsEngine`（No-JS ファースト）とする**：
   - HTML5 / CSS3 / レイアウト / 広告ブロック / フォーム / タブサスペンドの完成度を最優先で引き上げ、静的・SSR サイト（Tier 1〜2）を超軽量に実用化する。
   - `<noscript>` を正しく表示する。
2. **Milestone 5 で `browser-js` の `JsEngine` トレイト裏に `rquickjs`（QuickJS-ng ベース）を第一採用として組み込む**：
   - **選定理由（省メモリ・高速起動の最優先判断）**:
     - 空ランタイムのメモリ使用量が **< 1 MB**、起動時間 **< 1 ms**、バイナリ増分 **約 0.5〜1 MB** と圧倒的に軽量。
     - 参照カウント GC（＋循環回収）によりヒープ膨張や長い GC ストップが起きにくく、ブラウザのタブ単位省メモリ設計と極めて相性が良い。
     - `JS_SetMemoryLimit`（厳密ヒープ上限）と `JS_SetInterruptHandler`（無限ループ Watchdog）がランタイム標準機能として備わっている。
     - ES2023 準拠度が高く実用 Web サイトでの互換性が良好。
   - **安全隔離**: C FFI 境界はすべて `browser-js` クレート内に厳格に閉じ込め、他コアエンジンクレートの `#![forbid(unsafe_code)]` を維持する。また Cargo feature `js-engine` によりコンパイル時完全除外も維持する。
   - 代替候補（Pure Rust の `boa_engine`）は `JsEngine` トレイト越しに将来差し替え可能な選択肢として残すが、標準構成は省メモリ・速度で優位な `rquickjs` とする。
3. **デフォルト `allowlist` ポリシーと厳格なリソースガードを必須とする**：
   - 初期設定は `javascript.mode = "allowlist"`（デフォルト OFF・`<noscript>` 表示・アドレスバーの `[JS]` ワンクリックでサイト別恒久許可）とし、JS 不要な大半の閲覧ページで VM 起動コスト自体を 0 に保つ（設定で `"enabled"` へ変更可）。
   - タブごとに独立した JS ランタイムを持ち、ヒープ上限（デフォルト 256 MiB）・実行時間 Watchdog（基本 2000 ms + ソース比例予算、上限 8 秒）・タブサスペンド時の完全破棄を強制する。ヒープ上限の 85% に達した場合は GC 後に JS をそのロードに限り停止し、OOM でタブが使用不能になる前に描画済み DOM を保持する。ヒープ上限は上限値であり、未使用時は割り当てられない。
   - 初期の 100 ms / 32 MiB では Polymer/YouTube の水和がタイムアウト・OOM していたため、基本予算を 2000 ms、ヒープを 128 MiB に引き上げた。その後、YouTube watch の水和は 128 MiB ではヒープ圧力ガード（85%）がサムネイル割り当て前に JS を停止し、検索・チャンネルでも一部サムネイルが欠けることが判明したため、2027-01-01 に既定を 256 MiB へ引き上げた後、YouTube の SPA 遷移で描画済み DOM を保持したままヒープが上限に近づく問題を受けて、最終的に既定を 0（無制限・ヒープ圧力ガードなし）へ変更した。`config.toml` で正の `max_heap_mb`（および子フレームの `frame_max_heap_mb`）を設定した場合のみ上限とガードが有効になる。

## 結果・トレードオフ

- **利点**:
  - 初期マイルストーンの実装複雑度を劇的に抑えつつ、早期に日常利用できるブラウザを完成させられる。
  - 広告ブロッカーと組み合わせることで、必要な UI スクリプトだけを省メモリで実行できる。
  - JS エンジン本体の差し替えや、超軽量 No-JS ビルドの維持が容易。
- **欠点・リスク**:
  - JIT を持たない軽量ランタイムは、巨大な SPA（Figma、Google Docs、重い React アプリ等）の計算速度では V8 に劣る。
  - **方針として許容**: それらの重量級 Web アプリは Chromium 系を使うべき領域であり、本ブラウザは「Chromium を使わなくていい日常の 8 割の Web 利用を圧倒的に軽くする」というポジションに徹する。

## 追記（2027-01-01）: ストリーミング `fetch` / `ReadableStream` 基盤

- **背景**: Phase 2（YouTube MSE/SABR）の前提として、`fetch()` が本文全体をバッファして返す同期ブリッジでは `Response.body.getReader().read()` を `await` できず、大容量メディアセグメントの逐次処理もできない。
- **決定**: QuickJS の単一スレッド・同期ホストブリッジという基本方針は維持しつつ、ネットワーク I/O を別スレッド/タスクで進め、タブワーカーのイベントループへ `UiToEngine::StreamWake` で合流通知する非同期経路を追加した。JS 側は `fetch()` の Promise をヘッダ到着時に解決し、`Response.body` を `ReadableStream` としてチャンク配送する。`DomHostBridge` には `streaming_fetch_supported` / `fetch_start` / `stream_pull` / `stream_cancel`、`JsEngine` には `stream_event` を追加し、`browser-js` は AVFoundation や `browser-net` の内部型に依存しない。`ReadableStream` は default reader、`cancel()`、`releaseLock()`、`tee()`、`Response.clone()`、`TextDecoder {stream:true}` の必要最小範囲を実装する。
- **結果**: `await fetch(...).body.getReader().read()` が同期 eval をブロックせず進み、`AbortController` による `AbortError` とネットワークキャンセル、バックプレッシャ（初期 4 permit + pull）、gzip/deflate/br の逐次展開が動作する。子フレーム・非 JS ホストは従来のブロッキング `fetch` にフォールバックする。`MediaSource` / `SourceBuffer` / SABR / デマルチプレクサは未実装であり、MSE 対応を偽装しない。詳細は `docs/09` §6.13。
