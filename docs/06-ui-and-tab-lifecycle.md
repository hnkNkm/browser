# 06. ミニマル GUI 設計＆非アクティブタブ自動サスペンド

本ブラウザは、学習コストゼロで誰でも直感的に使える **ミニマルな標準 GUI** と、多タブ展開時でもメモリ増大を抑え込む **非アクティブタブ自動サスペンド機構** を中核 UX とする。

---

## 1. ミニマル標準 GUI（`browser-ui`）

### 1.1 画面レイアウト（ワイヤーフレーム）

```text
+------------------------------------------------------------------------------+
| [● Wikipedia - Rust  x] [◌ GitHub (zzz)  x] [○ MDN Docs  x] [+]        [_][□][x] |  <- Tab Bar (32px)
+------------------------------------------------------------------------------+
| [<] [>] [↻]  [ 🔒 https://doc.rust-lang.org/book/   [🛡 4][JS] [☆] ]  [↓] [≡] |  <- Nav Bar (38px)
+------------------------------------------------------------------------------+
|  (optional) Find: [ layout          ]  3 / 12  [▲] [▼] [Aa] [x]              |  <- Find Overlay (32px)
+------------------------------------------------------------------------------+
|                                                                              |
|                                                                              |
|                         Web Page Viewport Area                               |
|                     (Rendered via browser-engine)                            |
|                                                                              |
|                                                                              |
+------------------------------------------------------------------------------+
| https://doc.rust-lang.org/std/vec/struct.Vec.html                            |  <- Floating Status (on hover)
+------------------------------------------------------------------------------+
```

### 1.2 UI コンポーネント一覧
1. **Tab Bar（高さ 32px）**
   - 各タブに Favicon・タイトル（省略記号付き）・閉じるボタンを表示。
   - **サスペンド中タブの視覚表現**: タイトル文字色を薄く（opacity 0.55）し、アイコン横に小さな休止マーク（`◌` / 淡いドット）を表示して「メモリ解放済み」であることを一目で把握可能にする。
   - ピン留めタブ（右クリックメニューで切替）は左端にコンパクト表示し、自動サスペンド対象外とする。
2. **Navigation Bar（高さ 38px）**
   - **戻る (`<`) / 進む (`>`) / 再読み込み (`↻`)・停止 (`×`)** ボタン。
   - **Omnibox（アドレスバー兼検索バー）**:
     - 左端: セキュリティアイコン（`https` 鍵 / `http` 警告 / `about` 情報）。
     - 入力中: `browser-storage` から履歴（FTS5）＋ブックマークをリアルタイム検索し、最大 8 件の候補ドロップダウンを表示。
     - URL 判定規則: スキーム付き、またはドットを含み空白を含まない文字列（例: `example.com`, `localhost:8080`）は URL としてナビゲーション。それ以外は設定済み検索エンジン（デフォルト: DuckDuckGo）で検索。
     - 右端バッジ:
       - **広告ブロッカーバッジ (`🛡 N`)**: 現在のタブでブロックした件数を表示。クリックで当該ホストのブロック ON/OFF を即切替。
       - **JS バッジ (`JS`)**: 当該ホストの JS 有効/無効表示＆ワンクリック切替（Stage 1 以降）。
       - **ブックマーク星 (`☆`/`★`)**: 現在のページをワンクリックでブックマーク追加/編集。
   - **ダウンロードボタン (`↓`)**: 進行中はプログレスリング表示。クリックでダウンロード一覧ポップオーバーを展開。
   - **メニューボタン (`≡`)**: 新規タブ、履歴、ブックマーク一覧、ダウンロード、設定（`about:settings`）、メモリ状況（`about:memory`）、ズーム切替。
3. **Find-in-Page バー**
   - `Ctrl+F` / `Cmd+F` でビューポート右上にフローティング表示。
   - 入力に連動してインクリメンタル検索し、一致箇所を黄色（現在フォーカス中の一致をオレンジ）でビューポート上にハイライト矩形描画し、自動スクロールする。
4. **フローティングステータスバー**
   - リンクホバー時のみ左下に半透明オーバーレイでリンク先 URL を表示（常時下部バーを取らず画面領域を最大化）。

### 1.3 Chrome UI の描画方式（単一ウィンドウ・統一軽量ウィジェット層）
- **単一ウィンドウ＋複数タブ（v1 固定）**: 複数ウィンドウ同時管理を v1 スコープから外すことで、OS フレームバッファ（4K で 1 枚あたり約 32 MB）を常に 1 枚のみに抑え、イベントループとフォーカス状態管理を最小化する。
- GTK4 や AppKit のネイティブウィジェットを直接組み込むと、Linux / macOS / 将来 Windows で UI コードが 3 重になり、レイアウト不整合や巨大なツールキット依存（GTK4 だけで数十 MB の常駐メモリ）が発生する。
- 代わりに `browser-ui` では、**`browser-gfx`（`tiny-skia` + `cosmic-text`）上で直接描画する極小カスタムウィジェット層**（ボタン、テキスト入力、タブストリップ、ポップオーバーリストのみ、計 1000〜2000 行規模）を実装する。
- **ネイティブ連携が必要な箇所だけ `browser-platform` 経由で OS 機能を使う**:
  - ファイル選択/保存ダイアログ（`rfd` 等）
  - クリップボード（`arboard`）
  - IME 入力（`winit` の IME イベント）
  - システムライト/ダークテーマ検知（`prefers-color-scheme` および Chrome 配色の自動切替）

### 1.4 標準キーボードショートカット

`Mod` は Linux で `Ctrl`、macOS で `Cmd`（`Super`）とする。

| 操作 | ショートカット |
| --- | --- |
| 新規タブ | `Mod + T` |
| タブを閉じる | `Mod + W` |
| 閉じたタブを復元 | `Mod + Shift + T` |
| 次 / 前のタブ | `Ctrl + Tab` / `Ctrl + Shift + Tab`（macOS は `Cmd + Option + →/←` も対応） |
| タブ 1〜8 へ移動 / 末尾タブ | `Mod + 1`〜`8` / `Mod + 9` |
| アドレスバーにフォーカス | `Mod + L`（または `Alt + D`） |
| 再読み込み / キャッシュ無視再読込 | `Mod + R`（または `F5`） / `Mod + Shift + R` |
| 戻る / 進む | `Alt + ←/→`（macOS: `Cmd + [/]`） |
| ページ内検索 / 次 / 前 | `Mod + F` / `Enter`（`Mod + G`） / `Shift + Enter`（`Mod + Shift + G`） |
| ブックマーク追加 | `Mod + D` |
| 履歴 / ダウンロード表示 | `Mod + H`（macOS: `Cmd + Y`） / `Mod + J` |
| ズーム 拡大 / 縮小 / リセット | `Mod + +` / `Mod + -` / `Mod + 0` |
| 読み込み中止 / 検索バー閉じる | `Escape` |

---

## 2. ページ内検索（Find-in-Page）設計

1. `UiToEngine::FindInPage { query, case_sensitive }` を受信したら、エンジンは現在の `LayoutBox` / `DomTree` から **可視テキスト（`display: none` / `visibility: hidden` を除外）を連結した検索インデックス** を一時生成する（各文字オフセットと `(FragmentId, glyph_index)` の対応を保持）。
2. クエリ一致箇所のテキスト範囲からバウンディング矩形（`Vec<Rect>`）を算出し、`DisplayList` の最前面オーバーレイとしてハイライト描画する。
3. `FindNext` で現在インデックスを進め、対象矩形がビューポート外であれば中央付近へスクロールする。
4. `ClearFind` 時に検索インデックスを破棄してメモリを解放する。

---

## 3. 非アクティブタブ自動サスペンド設計（`TabLifecycleManager`）

### 3.1 タブ状態遷移マシン

```mermaid
stateDiagram-v2
    [*] --> Active: タブ作成・選択
    Active --> BackgroundWarm: 別タブへ切替 (SetVisibility false)
    BackgroundWarm --> Active: タブ再選択 (即座に表示)
    BackgroundWarm --> Suspended: アイドル閾値超過 OR メモリ圧迫 (LRU)
    Suspended --> Restoring: タブ再選択
    Restoring --> Active: キャッシュ/通信から復元＋スクロール＆フォーム再適用
    Active --> [*]: CloseTab
    BackgroundWarm --> [*]: CloseTab
    Suspended --> [*]: CloseTab
```

### 3.2 各状態のメモリ保持範囲

| 状態 | 保持するもの | 解放するもの | 目安メモリ |
| --- | --- | --- | --- |
| **Active** | DOM Arena, Style, Layout, DisplayList, 表示中タイル, 画像キャッシュ参照, JS VM | なし | 30〜80 MB |
| **BackgroundWarm** | DOM Arena, Style, Layout, JS VM（タイマー間引き: 最小 1000ms） | **ラスタライズ済みタイル、表示用フレームバッファ、タブ専用一時デコード画像** | 15〜40 MB |
| **Suspended** | **`TabSnapshot` のみ** | **DOM Arena, Style, Layout, DisplayList, JS VM を完全 `drop()`** | **< 200 KB** |

### 3.3 `TabSnapshot` データ構造

```rust
pub struct TabSnapshot {
    pub tab_id: TabId,
    pub url: Url,
    pub title: String,
    pub favicon_png: Option<Vec<u8>>, // 圧縮PNGのまま保持（数KB）
    pub scroll_x: f32,
    pub scroll_y: f32,
    pub zoom: f32,
    pub history_stack: Vec<SessionHistoryEntry>,
    pub history_index: usize,
    /// 非パスワードフォーム入力の退避（復元時に再投入）
    pub form_drafts: Vec<FormDraftEntry>,
    pub suspended_at: Instant,
}
```

### 3.4 サスペンド発火トリガーと除外ルール

1. **時間ベース自動サスペンド**:
   - `BackgroundWarm` 遷移後、`config.memory.tab_suspend_after_secs`（デフォルト **300 秒 = 5 分**）経過したら自動サスペンド。
   - Warm 化（タイル・フレームバッファ破棄）はバックグラウンド遷移後 **10 秒** で実行し、即座に数〜十数 MB を回収する。
2. **メモリ圧力ベース（LRU）サスペンド**:
   - 30 秒ごとに `MemoryReport` を集計。
   - 総推定メモリが `config.memory.soft_limit_mb`（デフォルト **256 MB**）を超えた場合、最も古い非アクティブタブ（LRU）から順に目標値を下回るまで即座にサスペンドし、画像/グリフキャッシュもトリムする。
3. **サスペンド除外ルール**:
   - アクティブタブは対象外。
   - ピン留めされたタブはデフォルト除外（設定で変更可）。
   - ダウンロード開始直後の遷移中タブは完了まで除外。
   - `about:` 内部ページは元々軽量なため除外。
4. **復元時の高速化**:
   - 再選択時は `RestoreTab { snapshot }` を送信し、まず HTTP キャッシュ（L1/L2）から即座にページを再構築する（オフラインでもキャッシュがあれば復元可能）。
   - 初回レイアウト完了直後に `snapshot.scroll_y` と `snapshot.form_drafts` を自動適用し、ユーザにはサスペンドを意識させない体験を提供する。
5. **OS への物理メモリ即時返却（アロケータ連携）**:
   - タブのサスペンドやクローズで `DomTree` / `LayoutTree` / `JsEngine` を `drop()` した直後、グローバルアロケータ（`mimalloc`）のメモリ回収フックを呼び出し、解放済みページを OS へ速やかに返却することで実測 RSS を即座に低下させる。

### 3.5 起動時セッション遅延復元（Lazy Session Restore）
- 終了時およびタブ構成変化時（デバウンス 2 秒）に、全タブの `TabSnapshot` とアクティブタブ位置を `browser-storage` の `session_tabs` テーブルへ永続化する。
- 次回起動時（`config.general.restore_session = true`）は、**アクティブタブ 1 つだけ**を `Active` として読み込み、**その他のタブは初回から `Suspended` 状態（DOM/Layout/JS 未構築）でタブバーに配置**する。
- これにより、前回 20 タブ開いたまま閉じても、再起動時間 < 200 ms・起動直後メモリ増分ほぼゼロで作業を再開できる。
