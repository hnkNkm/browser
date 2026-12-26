# 02. 全体アーキテクチャ

## 1. システム全体像

本ブラウザは、**「単一バイナリ・マルチスレッド・タブ単位 Arena 隔離」** を基本アーキテクチャとし、将来のマルチプロセス化（タブごとのサンドボックスプロセス分離）を見据えて UI 層とエンジン層の間を **非同期メッセージパッシング（チャネル）** で明確に疎結合化する。

```mermaid
flowchart TB
    subgraph UI["UI / Main Thread (browser-app / browser-ui)"]
        Winit["Window & Input Loop (winit)"]
        Chrome["Browser Chrome UI (Tabs / Omnibox / Find / Menus)"]
        TabMgr["Tab Lifecycle & Suspend Manager"]
        Compositor["Frame Presenter (softbuffer / tiny-skia)"]
    end

    subgraph Storage["Persistence Layer (browser-storage)"]
        SQLite["SQLite (Bookmarks / History / Downloads / Cookies / SiteSettings)"]
        Config["Config (config.toml)"]
    end

    subgraph Net["Network Runtime - Tokio (browser-net / browser-blocker)"]
        Blocker["Ad & Tracker Blocker (Pre-request & Cosmetic)"]
        HttpClient["HTTP/1.1 & HTTP/2 + rustls Client"]
        Cache["HTTP Cache (Memory + Disk LRU)"]
        Downloader["Download Stream Manager"]
    end

    subgraph Engine["Tab Engine Workers (browser-engine)"]
        direction TB
        Html["HTML5 Parser -> Arena DOM"]
        Css["CSS3 Parser + Style Cascade"]
        Layout["Layout Engine (Block/Inline/Flex/Table/Grid)"]
        Paint["Paint -> DisplayList -> Tile Rasterizer"]
        Js["Optional JsEngine Sandbox (Phase 4+)"]
        Html --> Css --> Layout --> Paint
        Js <--> Html
    end

    Winit --> Chrome
    Chrome <--> TabMgr
    TabMgr <-->|"UiToEngine / EngineToUi channels"| Engine
    Engine <-->|"ResourceRequest / Response"| Blocker
    Blocker --> HttpClient
    HttpClient <--> Cache
    Chrome <--> Storage
    HttpClient <--> Storage
    Downloader <--> Storage
    Paint -->|"Rendered Frame / Tiles"| Compositor
```

---

## 2. Cargo Workspace クレート構成

各責務を独立したクレートに分割し、**単体テストの容易さ・コンパイル時間の短縮・実装エージェントの並列作業性** を確保する。

```text
browser/
├── Cargo.toml                      # Workspace ルート
├── crates/
│   ├── browser-common/             # 共通型（Url, Color, Rect, Size, NodeId, TabId, Error, 文字列インターン）
│   ├── browser-platform/           # OS 抽象化（ディレクトリパス、システムフォント検出、クリップボード、ファイルダイアログ、修飾キー）
│   ├── browser-dom/                # Arena ベース DOM ツリー、ノード操作、イベント型、DOM 変更追跡
│   ├── browser-html/               # フルスクラッチ HTML5 トークナイザ＆ツリービルダー
│   ├── browser-css/                # フルスクラッチ CSS3 トークナイザ、パーサ、セレクタ、カスケード、ComputedStyle
│   ├── browser-layout/             # フルスクラッチ レイアウトエンジン（Box 生成、Block/Inline/Flex/Positioned/Table/Grid、テキスト折返し）
│   ├── browser-gfx/                # DisplayList、ソフトウェアラスタライザ抽象、フォントシェーピング＆グリフキャッシュ、画像デコードキャッシュ
│   ├── browser-blocker/            # 広告・トラッカーフィルタパーサ、高速URLマッチャ、コスメティックルール抽出
│   ├── browser-net/                # HTTP/HTTPS/file/about フェッチャ、Cookie、HTTPキャッシュ、ダウンロードマネージャ
│   ├── browser-js/                 # JsEngine トレイト定義、DOM/Event/Fetch バインディング、サンドボックス実装（段階導入）
│   ├── browser-storage/            # SQLite 永続化（ブックマーク、履歴、ダウンロード、サイト設定）、config.toml 管理
│   ├── browser-engine/             # タブ単位のページライフサイクル統合（Nav -> Parse -> Style -> Layout -> Paint -> Input/HitTest）
│   ├── browser-ui/                 # ミニマル GUI Chrome（タブバー、アドレスバー、ページ内検索、履歴/ブックマーク/DLパネル）
│   └── browser-app/                # バイナリエントリポイント（winit イベントループ、スレッド起動、タブサスペンド調停）
└── docs/                           # 設計ドキュメント（本ディレクトリ）
```

### クレート依存グラフ（厳格な DAG）

循環依存を禁止し、下位レイヤーほど依存を少なく保つ。

```mermaid
graph BT
    common[browser-common]
    platform[browser-platform] --> common
    dom[browser-dom] --> common
    html[browser-html] --> dom
    css[browser-css] --> dom
    blocker[browser-blocker] --> common
    storage[browser-storage] --> common
    storage --> platform
    net[browser-net] --> common
    net --> blocker
    net --> storage
    gfx[browser-gfx] --> common
    gfx --> platform
    layout[browser-layout] --> dom
    layout --> css
    layout --> gfx
    js[browser-js] --> dom
    js --> common
    engine[browser-engine] --> html
    engine --> css
    engine --> layout
    engine --> gfx
    engine --> net
    engine --> js
    ui[browser-ui] --> common
    ui --> gfx
    ui --> storage
    ui --> platform
    app[browser-app] --> ui
    app --> engine
    app --> net
    app --> storage
    app --> platform
```

> [!NOTE]
> `browser-dom`, `browser-html`, `browser-css`, `browser-layout`, `browser-blocker` は OS・ウィンドウ・ネットワークに一切依存しない純粋 Rust クレートである。これにより、ヘッドレス環境（CI や Linux ターミナル上）で高速なユニットテスト・ファズテスト・ベンチマークを実行できる。

---

## 3. スレッドモデルと並行制御

UI の応答性（60 fps）をネットワーク待ちや重い HTML/CSS パースでブロックしないため、スレッド責務を以下の 4 系統に分離する。

| スレッド系統 | 担当クレート | 役割とルール |
| --- | --- | --- |
| **1. Main / UI Thread (1本)** | `browser-app`, `browser-ui`, `browser-gfx` (present) | OS ウィンドウイベント処理（`winit` は macOS 要件上メインスレッド必須）、Chrome UI 描画、タブのレンダリング済みフレーム合成、ユーザ入力の振り分け。**重いパースや同期 I/O を絶対に行わない。** |
| **2. Network Async Runtime (Tokio マルチスレッド: 2〜4本)** | `browser-net`, `browser-blocker` | 非同期 HTTP/TLS 通信、コネクションプール、広告ブロック判定、HTTP キャッシュ読み書き、ダウンロードのストリーミング保存。 |
| **3. Tab Engine Workers (アクティブタブ優先のプール / タブ単位ワーカー)** | `browser-engine`, `browser-html`, `browser-css`, `browser-layout`, `browser-js` | HTML/CSS パース、スタイル解決、レイアウト計算、DisplayList 生成、タイルラスタライズ、ヒットテスト、JS 実行。**各タブの `TabEngineState` は独立して所有され、共有ミュータブル状態を持たない。** |
| **4. Storage / Decode Worker (1〜2本)** | `browser-storage`, `browser-gfx` (image decode) | SQLite 書き込み・FTS5 検索、画像のバックグラウンドデコード、フィルタリストのコンパイル。 |

### タブワーカー割り当て方針（省メモリ最適化）
- タブごとに OS スレッドを無制限に立てるとスタック領域だけでメモリが増える（1 スレッド数 MB）。
- そのため、**論理的な `TabDocument` 構造体** を固定サイズのスレッドプール（例: CPU コア数の半分、最小 2・最大 4）上の Actor / Task として処理する設計とする。
- アクティブなタブのタスクに高優先度を与え、バックグラウンドタブの描画・再レイアウトは一時停止する。

---

## 4. UI ⇔ Engine 間のメッセージプロトコル

将来のマルチプロセス化に備え、UI と Engine のやり取りはすべてシリアライズ可能なコマンド／イベント列挙型（`browser-common` または `browser-engine::ipc`）に限定する。

### `UiToEngine`（UI からタブエンジンへの指示）

```rust
pub enum UiToEngine {
    // ナビゲーション
    Navigate { tab_id: TabId, url: Url, referrer: Option<Url> },
    Reload { tab_id: TabId, bypass_cache: bool },
    Stop { tab_id: TabId },
    GoBack { tab_id: TabId },
    GoForward { tab_id: TabId },

    // ビューポート・表示
    Resize { tab_id: TabId, width: u32, height: u32, scale_factor: f32 },
    Scroll { tab_id: TabId, delta_x: f32, delta_y: f32 },
    SetZoom { tab_id: TabId, zoom: f32 },

    // 入力イベント
    PointerMove { tab_id: TabId, x: f32, y: f32 },
    PointerDown { tab_id: TabId, x: f32, y: f32, button: MouseButton, modifiers: Modifiers },
    PointerUp { tab_id: TabId, x: f32, y: f32, button: MouseButton, modifiers: Modifiers },
    KeyInput { tab_id: TabId, key: KeyEvent },
    TextInput { tab_id: TabId, text: String },

    // ページ内検索
    FindInPage { tab_id: TabId, query: String, case_sensitive: bool },
    FindNext { tab_id: TabId, forward: bool },
    ClearFind { tab_id: TabId },

    // ライフサイクル・メモリ管理
    SetVisibility { tab_id: TabId, visible: bool },
    TrimMemory { tab_id: TabId, level: MemoryTrimLevel }, // Warm: 画像/タイル破棄
    SuspendTab { tab_id: TabId },                         // Cold: Snapshot返却後にDOM等全破棄
    RestoreTab { tab_id: TabId, snapshot: TabSnapshot },
    CloseTab { tab_id: TabId },
}
```

### `EngineToUi`（タブエンジンから UI への通知）

```rust
pub enum EngineToUi {
    // 読み込み状態
    LoadStarted { tab_id: TabId, url: Url },
    LoadProgress { tab_id: TabId, progress: f32 }, // 0.0..=1.0
    LoadFinished { tab_id: TabId, final_url: Url, security: SecurityState },
    LoadFailed { tab_id: TabId, url: Url, error: LoadError },

    // メタデータ更新
    TitleChanged { tab_id: TabId, title: String },
    FaviconChanged { tab_id: TabId, rgba: Vec<u8>, width: u32, height: u32 },
    HistoryStateChanged { tab_id: TabId, can_go_back: bool, can_go_forward: bool },
    BlockedCountChanged { tab_id: TabId, count: u32 },

    // インタラクションフィードバック
    HoverUrlChanged { tab_id: TabId, url: Option<Url> },
    CursorChanged { tab_id: TabId, cursor: CursorIcon },
    OpenNewTab { url: Url, background: bool },
    StartDownload { url: Url, suggested_filename: Option<String> },
    FindResults { tab_id: TabId, current: usize, total: usize },

    // 描画フレーム（ダブルバッファ / 共有 Pixmap）
    FrameReady { tab_id: TabId, frame: RenderedFrame },

    // サスペンド完了通知（軽量スナップショットをUI側へ引き渡し）
    TabSuspended { tab_id: TabId, snapshot: TabSnapshot },
    MemoryReport { tab_id: TabId, stats: TabMemoryStats },
}
```

---

## 5. エラー処理とクラッシュ耐性

- **エンジンクレートのパニック禁止方針**:
  - 外部入力（壊れた HTML、不正な CSS、異常な UTF-8、巨大な画像サイズ）に対して `.unwrap()` / `.expect()` を禁止する。
  - タブワーカーの境界で `std::panic::catch_unwind` を設置し、万が一特定タブのレイアウトやパースでパニックが発生してもブラウザ全体が落ちず、該当タブのみ「タブがクラッシュしました（再読み込みボタン）」エラー画面にフォールバックする。
- **メモリ統計の可視化**:
  - 各サブシステム（DOM Arena、Style、Layout、画像キャッシュ、グリフキャッシュ、HTTP キャッシュ、ブロッカー）が自身の推定メモリ使用量を返すトレイト `MemoryUsage { fn estimated_bytes(&self) -> usize; }` を実装する。
  - `about:memory` ページで内訳を常時確認でき、メモリ回帰テストやサスペンド判断に利用する。
