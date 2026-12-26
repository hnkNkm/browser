# 05. インタラクション・フォーム・JavaScript 段階導入設計

実用的なブラウザとして「読むだけ」から「検索・ログイン・操作する」へ進むためのイベント処理・フォーム機能、および JavaScript の段階的導入アーキテクチャを定義する。

---

## 1. ヒットテストとイベントディスパッチ（`browser-engine`）

### 1.1 ヒットテスト（Hit Testing）
マウス移動・クリック座標 `(x, y)`（ビューポート座標 + スクロールオフセット）から対象の `NodeId` を特定する。
- **走査順**: ペイント順（Stacking Context / Display 順）の **完全逆順** で最前面の Fragment から判定する。
- クリップ領域（`overflow: hidden / scroll`）の外側にある子要素はヒットさせない。
- `pointer-events: none` の要素は透過して背面を判定する。

### 1.2 DOM イベントモデル
イベントは以下の 3 フェーズ（W3C UI Events 準拠）で伝播する：
1. **Capture Phase**: `Document` → 対象ノードの親
2. **Target Phase**: 対象ノード
3. **Bubble Phase**: 対象ノードの親 → `Document`

- `preventDefault()` が呼ばれなかった場合のみ **Default Action** を実行する：
  - `<a href="...">` クリック: 通常クリックで同一タブ遷移、`Ctrl/Cmd+Click` または中クリックでバックグラウンド新規タブを開く。
  - `<label for="...">` クリック: 対応するフォームコントロールへフォーカス/トグル転送。
  - `<input type="submit">` / `<button type="submit">` クリック、またはテキスト入力中の `Enter`: 所属 `<form>` を送信。
  - テキスト上でのドラッグ: 選択範囲（`Selection { anchor, focus }`）を更新し、`Ctrl/Cmd+C` で OS クリップボードへコピー。

### 1.3 動的擬似クラスと最小再描画
- ポインタ移動時に前回の `:hover` チェーンと新しい `:hover` チェーンの差分を取り、変化したノードのみ `dirty_style` を立てる。
- フォーカス移動時（クリック / `Tab` / `Shift+Tab`）に `:focus` / `:focus-visible` を更新する。
- リンクホバー時は `EngineToUi::HoverUrlChanged` と `CursorChanged(Pointer)` を UI へ通知する。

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
| `<select>` / `<option>` | `selected_index: usize`, `is_open: bool` | クリック時にドロップダウンオーバーレイを展開して選択 |

### 2.2 フォーム送信（Form Submission）
- `method="get"`（デフォルト）: 入力値を `application/x-www-form-urlencoded` 形式でエンコードし、`action` URL のクエリ文字列としてナビゲーション。
- `method="post"`:
  - `enctype="application/x-www-form-urlencoded"`（デフォルト）
  - `enctype="multipart/form-data"`（バウンダリ生成）
  - リクエストボディを `browser-net` へ渡して POST ナビゲーションを実行する。

### 2.3 サスペンド時のフォーム状態保持
- タブが自動サスペンドされる際、各フォームコントロールの入力内容（**`type="password"` を除く！セキュリティ上の理由でパスワード値は保持しない**）を `(element_name_or_path, value)` として `TabSnapshot` に退避し、復元時に再適用する。

---

## 3. JavaScript 段階的導入アーキテクチャ（`browser-js`）

フルスクラッチブラウザで JS エンジン（JIT 付き V8 相当）までゼロから自作すると数年かかり、さらにメモリ消費が膨れ上がる。本設計では [ADR-0004](./adr/0004-javascript-strategy.md) に基づき、**`JsEngine` トレイトによるプラガブル＆段階的導入**を採用する。

### 3.1 段階的ロードマップ

| ステージ | 実装内容 | 目標メモリ増分 / タブ |
| --- | --- | --- |
| **Stage 0 (M0〜M4)** | `NoopJsEngine`（JS 無効）。`<noscript>` を通常レンダリング。静的・SSR サイトとフォームの完成度を極限まで高める。 | **0 MB** |
| **Stage 1 (M5 前半)** | 超軽量 JS ランタイム（**第一採用: `rquickjs` / QuickJS-ng**、参照カウント GC・空ランタイム < 1 MB・起動 < 1 ms）を `JsEngine` トレイト裏に接続。最小 DOM/Event/Timer/Console バインディングを実装。 | **< 5〜12 MB** |
| **Stage 2 (M5 後半〜v1.0)** | `fetch`, `localStorage`, `history.pushState`, `MutationObserver` 基本, `classList`, `dataset`, `innerHTML`（`browser-html` フラグメントパーサ呼び出し）を拡充し、Tier 3 サイトに対応。 | **< 32 MB（上限キャップ）** |

### 3.2 `JsEngine` 抽象トレイト

```rust
pub struct JsLimits {
    pub max_heap_bytes: usize,        // デフォルト: 32 * 1024 * 1024 (32 MB)
    pub max_execution_ms: u64,        // 1イベント/スクリプトあたりの上限: 50 ms〜200 ms
    pub max_call_stack_depth: usize,  // デフォルト: 256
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

### 3.3 `DomHostBridge`（DOM 公開 API の最小実用セット）

DOM ツリー本体は `browser-dom` の Arena に置いたまま、JS 側には軽量な `NodeId` ラッパーハンドルのみを渡す。

- **Document / Node 検索**: `getElementById`, `querySelector`, `querySelectorAll`（`browser-css` のセレクタマッチャを再利用！）, `getElementsByClassName`, `getElementsByTagName`
- **DOM 構築・変更**: `createElement`, `createTextNode`, `appendChild`, `insertBefore`, `removeChild`, `remove`, `textContent`, `innerHTML`, `getAttribute`, `setAttribute`, `removeAttribute`, `classList`, `style`（インラインスタイル更新）
- **イベント**: `addEventListener`, `removeEventListener`, `preventDefault`, `stopPropagation`
- **Window / Web APIs**: `setTimeout`, `clearTimeout`, `setInterval`, `clearInterval`, `requestAnimationFrame`, `fetch`（`browser-net` 経由、CORS / Same-Origin 検査付き）, `location`, `history.pushState/replaceState`, `localStorage` / `sessionStorage`, `console.log/warn/error`

### 3.4 スクリプト制御・省リソース保護
- **ブロッカー連携**: `<script src="...">` は `browser-blocker` により広告・トラッカースクリプトが事前遮断されるため、JS エンジンが不要な重スクリプトを実行すること自体を防ぐ。
- **サイト単位 JS トグル（デフォルト `allowlist` モード）**:
  - 初期ポリシーは `javascript.mode = "allowlist"`（デフォルト OFF・`<noscript>` 表示・アドレスバーの `[JS]` バッジ 1 クリックでそのホストを恒久許可）とする。これにより、日常閲覧の大多数を占める記事・ドキュメントサイトで JS VM 自体を起動せず、起動時間・CPU・メモリ消費を極限まで抑えられる。
  - 設定ファイル `config.toml` で `"enabled"`（全サイトデフォルト ON・サイト単位で OFF 可能）や `"disabled"` へ変更可能とする。
- **Watchdog（暴走防御）**: スクリプト実行が `max_execution_ms` を超えるかヒープが `max_heap_bytes` に達したら安全に中断し、タブをフリーズさせない。`max_execution_ms` は小規模スクリプトの基本予算とし、大きなスクリプト/モジュールにはソースサイズに比例した追加予算（512 バイトあたり 1 ms、上限 8 秒）を与える（YouTube の 1.26 MB バンドル対策）。単発のタイムアウトでは VM を破棄せず残りのスクリプトと `DOMContentLoaded`/`load` を継続し、同一ロードで 3 回タイムアウトした場合に JS を無効化する。ヒープ上限超過時は即座に破棄する。ブートストラップ API の初期化中のみ最低 8 MiB のヒープを許可し、完了後に設定された `max_heap_bytes` を適用する。
- **サスペンド時の完全破棄**: タブサスペンド時に `JsEngine` インスタンスを丸ごと `drop()` し、タイマー・クロージャ・JS ヒープを 100% 解放する。
