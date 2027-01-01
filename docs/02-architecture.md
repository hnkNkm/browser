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
        Frames["FrameTree / FrameDocument<br/>(shared NetClient / Storage / Rasterizer / tile cache)"]
        Js["Optional JsEngine Sandbox<br/>(QuickJS; per-child realms)"]
        Html --> Css --> Layout --> Paint
        Frames --> Paint
        Js <--> Html
        Js <--> Frames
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
│   ├── browser-platform/           # OS 抽象化（ディレクトリパス、システムフォント検出、クリップボード、ファイルダイアログ、修飾キー、macOS ウィンドウ色空間一致）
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
    net --> platform
    net --> blocker
    net --> storage
    gfx[browser-gfx] --> common
    layout[browser-layout] --> common
    layout --> dom
    layout --> css
    layout --> gfx
    js[browser-js] --> dom
    js --> common
    engine[browser-engine] --> common
    engine --> html
    engine --> dom
    engine --> css
    engine --> layout
    engine --> gfx
    engine --> net
    engine --> js
    engine --> storage
    ui[browser-ui] --> common
    ui --> gfx
    ui --> storage
    ui --> platform
    app[browser-app] --> common
    app --> ui
    app --> engine
    app --> net
    app --> gfx
    app --> blocker
    app --> storage
    app --> platform
```

> [!NOTE]
> `browser-dom`, `browser-html`, `browser-css`, `browser-layout`, `browser-blocker` は OS・ウィンドウ・ネットワークに一切依存しない純粋 Rust クレートである。これにより、ヘッドレス環境（CI や Linux ターミナル上）で高速なユニットテスト・ファズテスト・ベンチマークを実行できる。

`browser-platform` は macOS でのみ `objc2` / `objc2-app-kit` / `objc2-foundation` を依存し（`raw-window-handle` は共通）、`softbuffer` が提示する deviceRGB の `CGImage` に合わせて `NSWindow` の色空間を deviceRGB に設定する（[ADR-0008](./adr/0008-macos-window-color-space.md)）。`browser-platform` は `#![deny(unsafe_code)]` とし、AppKit の `NSView` 参照 1 箇所だけに `#[allow(unsafe_code)]` と `SAFETY:` コメントを付ける（他のライブラリクレートは `#![forbid(unsafe_code)]` を維持）。

---

## 3. スレッドモデルと並行制御

UI の応答性（60 fps）をネットワーク待ちや重い HTML/CSS パースでブロックしないため、スレッド責務を以下の系統に分離する。

| スレッド系統 | 担当クレート | 役割とルール |
| --- | --- | --- |
| **1. Main / UI Thread (1本)** | `browser-app`, `browser-ui`, `browser-gfx` (present) | OS ウィンドウイベント処理（`winit` は macOS 要件上メインスレッド必須）、Chrome UI 描画、タブのレンダリング済みフレーム合成、ユーザ入力の振り分け。**重いパースや同期 I/O を絶対に行わない。** |
| **2. Network Async Runtime (Tokio: 2 ワーカー `browser-net`) + 合流ライタ** | `browser-net`, `browser-blocker` | 非同期 HTTP/TLS 通信、コネクションプール、広告ブロック判定、ダウンロードのストリーミング保存。ディスク HTTP キャッシュは `browser-net-cache` 合流書き戻しスレッド（`PendingWrite`/`dirty`/`pending_removals`/Condvar、キーごと 1 `DiskSlot`、非ブロッキング `put`、最新 body 優先、pending もディスク予算/LRU に計上、`clear()` は遅延ディスク索引走査をスキップしメモリ/dirty/pending-removals を同期クリア後にライタのディスク削除を待ち、stale in-flight は generation で破棄、`load_disk_index` は孤立 `.body`/残存 `.tmp`/壊れた `.meta`/重複 stem/予算 eviction 済み stem を削除）、Cookie 永続化は `CookieQueue` + Condvar の `browser-net-cookie` 合流ライタ（キー `(domain,path,name)` 最新 upsert/削除優先、キー間 FIFO、in-flight 分離、pending はソフト上限 4096（警告 1 回で拡張、通常飽和では同期フォールバックせず閉じたワーカーのみ）・ハード上限 16384（最古の非 in-flight を警告付きで破棄、evict 不能なら新規を破棄し `dropped` カウント））が担当し、公開同期 API は索引 / pending を同期更新する。TLS コネクタの遅延構築は `spawn_blocking`。 |
| **3. Tab Engine Worker (タブごとに 1 OS スレッド `tab-engine-{id}`)** | `browser-engine`, `browser-html`, `browser-css`, `browser-layout`, `browser-js` | HTML/CSS パース、スタイル解決、レイアウト計算、DisplayList 生成、タイルラスタライズ、ヒットテスト、JS 実行。**`PageEngine` は `!Send` でタブごとに独立所有し、共有ミュータブル状態を持たない。** スレッドプールではなくタブ単位スレッドで、停止時にリソースを解放する。 |
| **4. 補助スレッド** | `browser-storage`, `browser-net`, `browser-engine` | 履歴記録とサイト設定永続化はタブごとの順序付き `PersistWriter`（`persist-writer-{tab}`、容量 4096 の非ブロッキング `PersistQueue`（`Mutex<VecDeque>` + `Condvar`）、サイト設定は `(kind, host)` ごと最新値優先・履歴 FIFO、容量超過 / closed / dead 時は enqueue がコマンドを返し同期適用（黙った破棄なし、dropped カウンタ削除）、spawn 失敗時は同期フォールバック、`Drop` でクローズ/join）が担当。非同期ネットワーク経路のディスクキャッシュ読み取り / Cookie hydration / ダウンロード SQLite 処理と TLS コネクタ構築は `spawn_blocking`。画像デコードはタブワーカー上で同期実行する。 |

- **遅延初期化とブロッキング回避**: `browser-net` の TLS ルートストア / `TlsConnector` は最初の TLS ハンドシェイク時に `OnceLock` で構築し（コネクタ構築は `spawn_blocking`）、平文 HTTP や `file:` / `about:` の起動では OS ルートストアを読まない（証明書検証は常に有効）。ディスク HTTP キャッシュのインデックス走査は初回キャッシュアクセス時に遅延実行する。`HttpCache` は合流書き戻し状態（`PendingWrite`、`dirty`/`dirty_set`、`pending_removals`、`flush_waiters`、`clear_waiters`、`shutdown`、Condvar）とキーごとの `DiskSlot` を持ち、`put` は非ブロッキングで pending 上書きは最新 body を採用、pending body は `l2_bytes`/ディスク予算/LRU に計上、eviction/collision 順序を維持、stale/evicted な in-flight 完了は孤立ファイルを削除、書き込み失敗は `.tmp`/`.meta`/`.body` を掃除して slot を破棄、`get` の body 読み取り eviction は `(stem, generation, pending.is_none())` でガード、`clear()` は遅延ディスク索引走査をスキップしメモリ/dirty/pending-removals を同期クリア後にライタのディスク削除を待ち（同期契約維持）、stale in-flight は generation で破棄、`load_disk_index` は孤立 `.body`/残存 `.tmp`/壊れた `.meta`/重複 stem/予算 eviction 済み stem を削除、`flush`/`Drop` は drain する。`put_is_nonblocking`/`disk_index_loaded` があり、`cache_store` は索引ロード済み・ライタ稼働時は直接 `put`、それ以外は `spawn_blocking`、`cache_stats_async` を提供し、`file://` 取得は `spawn_blocking` で実行する。Cookie のネットワーク `Set-Cookie` 永続化は合流 `CookieQueue` + Condvar の `browser-net-cookie` ライタへ投入し（キー `(domain,path,name)` の最新 upsert/削除優先、キー間は初回挿入 FIFO、in-flight 分離、pending はソフト上限 4096（警告 1 回で拡張、通常飽和では同期フォールバックせず閉じたワーカーのみ）・ハード上限 16384（最古の非 in-flight を警告付きで破棄、evict 不能なら新規を破棄し `dropped` カウント））、ワーカーは `Storage::persist_cookies_batch` トランザクションで書き込み、`document.cookie` 書き込みは enqueue + 耐久フラッシュ、`Drop` は drain/join、spawn 失敗時は同期フォールバックする。ストレージのホットな文は `prepare_cached`（ブックマーク CRUD、履歴削除/件数、ダウンロード CRUD、Cookie clear/purge、`clear_history`/`clear_session`）を使い、`clear_all_data` はトランザクション内の単一 `execute_batch`。
- **ランタイムフロー（要点）**:
  - **ナビゲーション / ヘッドレス**: `EngineConfig::paint_on_load` は既定 `true` で読み込み時に 1 回ラスタライズする。ヘッドレス `--dump-dom` / `--dump-layout` は `false` で読み込み、`--headless-render` も `false` で読み込んで PNG 出力時に 1 回だけラスタライズする。
  - **ネットワーク / 永続化**: 応答パスはキャッシュ / Cookie の索引を同期更新し、ディスク書き込みは合流ライタ（`browser-net-cache` / `browser-net-cookie`）へオフロードする。`PageEngine::record_visit` / `persist_site_js` / `persist_site_blocker` はタブごとの順序付き `PersistWriter`（`persist-writer-{tab}`、容量 4096 の非ブロッキング `PersistQueue`（`Mutex<VecDeque>` + `Condvar`）、サイト設定は `(kind, host)` ごと最新値優先・履歴 FIFO）へ投入し、タブワーカーを待たせない（通常 enqueue は非ブロッキング）。容量超過 / closed / dead 時は enqueue がコマンドを返し `PersistWriter` が同期適用する（黙った破棄なし、dropped カウンタ削除）。サイト設定の `(kind, host)` ごと最新値優先と履歴 FIFO は維持され、spawn 失敗時は同期フォールバック、`Drop` はクローズして join する。メモリ内サイトポリシーは即時反映のまま。
  - **Chrome 描画**: `BrowserUi` は Chrome を 7 層（bars / tabs / nav / find / suggestions / panel / status）の `ChromeLayerCache` に入力シグネチャ付きでキャッシュする。`UiAction` は手動 `Hash`（Point 正規化ビット）を実装し、シグネチャは `Hash` で直接計算する（Debug 文字列割り当てなし）。各層シグネチャは描画に影響する入力のみに限定する（tabs: `display_title`、既存/新規タブの hover、ドラッグはアクティブ既存タブのみ、ローディング中のみ progress。nav: 高さ早期 return、可視閾値で hover フィルタ、loading/badges/downloads をゲート、focus/cursor/selection/preedit はフォーカス中/クランプ時のみ、placeholder/URL は描画時のみ、security。find: 閉じた/小ビューポート、total=0 時の current clamp、focus 時のみ cursor。suggestions: visibility ゲート、hover/selection 正規化、omnibox x/実効幅。panel: 閉じた/小ビューポート、anchor-right、scroll、可視 hover、アクティブパネルデータ、download id 省略。status: trim 後非空、幅 >32）。`build_display_list_if_changed_arc` は全層不変ならキャッシュ済み `Arc<DisplayList>` を返し、`App::rebuild_chrome` は display list 置換と領域 dirty 化を省略する。`ChromeLayerCache` は合成済み `Arc<DisplayList>` と層別項目数を所有し、層再構築時は項目を合成リストへ splice する（未変更層は move、変更層は `Arc::make_mut` で copy-on-write、遅延キャッシュをリセットするため `DisplayList` を再作成）。app は `chrome_dl: Option<Arc<DisplayList>>` を保持し、再構築前に旧参照を drop してキャッシュの一意性を保つ。`BrowserUi::build_display_list_arc` / `ChromeLayerCache::materialized_arc` を app が使い、`refresh_chrome_display_list` は `Arc::make_mut` の in-place splice 前に旧 Arc を drop、不変状態では Arc を再利用して領域作業を省略する（`update_chrome_cache` 早期 return）。所有権付き `build_display_list*` API は削除済みで、共有 Arc API（`build_display_list_arc`/`build_display_list_if_changed_arc`/`current_display_list_arc`）のみ残る（Arc 再利用、項目 clone なし）。
  - **タブ内ペイント**: ホバーは `StyleDiff` でペイント専用差分を判定し、`LayoutTree::update_styles_paint_only` で再レイアウトせず旧 / 新視覚境界のタイルだけ無効化する。`VisualViewport`（`root(scroll)`/`frame(scroll)`）をペイント専用更新・視覚行列/境界・`frame_content_matrix`・選択矩形・`visual_rect_for_node_rect` に通す。transform は祖先/自身の変換行列と transform-origin・内部スクロール・クリップ脱出補償で旧/新サブツリー境界を計算し、`box_visual_matrix` は sticky/fixed 変換（実効スクロール反転、フレーム内レイアウトは自ビューポートスクロール）・ローカル空間のクリップ脱出補償・回転/スキューされたクリップ脱出絶対配置を解決、`subtree_visual_bounds` は sticky/fixed 子孫で打ち切らず、防御上限は 65,536 box / 深さ 2048（box tree 最大深さ 1024）。opacity/z-index は変換付きサブツリー境界、背景画像 URL はロード済み画像を `PageImageResolver`/`FrameImageResolver` で再解決して再レイアウトなしで表示する。ホバー専用 CSS `background-image: url(...)` は `DocumentImageLoader` が parsed `sheets` + media context を受け取り、`load_backgrounds` が computed style に加えて `background`/`background-image` 宣言（`collect_background_urls`）を `@media` でフィルタして先読みし、`MAX_BACKGROUND_IMAGES` 共有・重複/失敗 URL 除外・CSP・キャンセル・ブロッカー/キャッシュを適用する（ホバー時の fetch なし。`var(--x)` カスタムプロパティ URL・ロード後 adopted stylesheet は未解決、`@container` ルールは無条件に先読みされ余分な fetch のみ）。ルート/子ローダは sheets を渡し、`child_refresh_images` は `doc.sheets` を渡す。スクロール / 検索次移動 / 子ローカル JS スクロール（ルート transform 下も写像したルートフレームビューポート矩形で部分無効化）/ 選択ドラッグと解除（変換対応 `selection_visual_rects`）も部分タイル無効化し、オフスクリーンタイルを保持する。子ホバー/選択は入れ子フレーム content matrix・祖先/ルート transform・子ビューポートクリップを通して写像し、`map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決（レイアウトエンジンは子レイアウトを zoom 1.0 で構築、写像ヘルパは単体テスト済み、統合テストはルート 200% zoom をカバー）、クリップ外の子矩形は `Rect::ZERO` でタイルを保持しつつ display list を再構築してオーバーレイキャッシュを破棄する。`apply_rect_composition` はルート矩形 + 子変更を合流し、ルート選択のクリア/置換・子選択クリア・子フォーカス変更・子コントロール/キーボード/テキスト/ファイル編集は部分無効化、子ホバーのレイアウト変更は `apply_child_rect_composition` を通る。子ナビゲーション/ロード完了（`navigate_child_frame_events`）・子フラグメントスクロール（`navigate_child_fragment`）・lazy ロード/trim（`check_lazy_frames_and_trim` は変更 `FrameId` を返す）・子/ルートフォーカス変更は、ルートのレイアウト/検索/ジオメトリが解決する場合に部分無効化する。ルートフォーカスは `pending_focus_generation`/`pending_root_focus_generation`・`recompute_focus_styles`（`:focus` を使う stylesheet がなければ省略、計算スタイル再利用）・`rebuild_layout_after_style_change` + `LayoutTree::visual_diff_rects` で、ペイント専用フォーカスは再レイアウトなし、レイアウト影響フォーカスは有界矩形または structural/canvas/>256 changed boxes/未解決で全体フォールバックする（ポインタ/キー/Tab/tick/子フォーカスへ配線、JS `element.focus()` は `load.rs` で追跡）。JS/ルート DOM 変更、未解決ジオメトリ（ルート選択/display list を含む）、`repaint_composed` フォールバック（placeholder/未ロード子フォーカス解除と子クリック stale-child フォールバック向けに限定）、非表示タブのフォーカス要求、変更 html/body キャンバス、非平行移動 transform とクリップ脱出スクロール補償の併用、非可逆/未解決 transform、上限超過、境界未解決は全体リセットへフォールバックする。`ScrollTileCache::assemble` とフルペイントはタブ内フレームバッファプール（最大 4 本 / 64 MiB、単体 256 MiB 上限。64 MiB 超は単体プールとして受け入れ、非表示タブは保持、リサイズで可視/非表示とも破棄、サスペンド/終了で破棄）を再利用し、旧フレームは `UiToEngine::RecycleFrameBuffer` で返却される。

### タブワーカー割り当て方針（省メモリ最適化）
- タブごとに 1 本の OS スレッド（`tab-engine-{id}`）を立て、その上で `PageEngine`（`!Send`）を所有する `TabWorker` を動かす。スレッドプールやタブ間の Actor 共有は行わない。
- スレッドは std `mpsc` で UI と通信し、`recv_timeout`（50 ms 周期ティック）でブロック待機する。可視タブの保留ホバーは 0 遅延でウェイクし、ポインタ移動バーストは合流する。ワーカーは単一 `Arc<EventLoopProxy>` を `Arc<Mutex<Option<Arc<EventLoopProxy<AppEvent>>>>>` で共有し、`register_worker_wakes` は全ワーカー登録後に早期 return、`next_loop_wake` はアイドルのアクティブのみタブで `None` を返して `ControlFlow::Wait` にする（ダウンロード/ロード 16 ms、バックグラウンドワーカー 1 Hz、dirty セッションの debounce、セッション期限超過は debounce 後に再試行）。
- 非アクティブタブは `BackgroundWarm`（10 秒）を経て `Suspended`（300 秒または 256 MB ソフト上限の LRU）でスナップショットを残してエンジンごと解放する（ピン留めタブは除外）。

### フレームモデル（ADR-0007）

- **1 タブ = 1 ワーカースレッドを維持**: 子フレーム用の OS スレッド、Tokio ランタイム、プロセス、`PageEngine` 複製は作らない。`PageEngine.frames: FrameTree` がルート直下・子文書内の `<frame>` / `<iframe>` ごとに `FrameDocument` を保持し、`FrameId(0)` はルート予約（子は 1 から）。`FrameDocument` は DOM / style / layout / display list / URL / title / origin / security / CSP / stylesheet / image 参照 / ロード状態 / 任意の子 JS リアルムだけを持ち、共有サービスへの参照は保持しない（`FrameServices` で分割借用）。
- **タブ単位で共有する資源**: `NetClient`（アプリ全体の `Arc<Inner>` を共有）、`Storage`（`Arc<Mutex<Storage>>`）、`Rasterizer`（画像キャッシュ・グリフキャッシュ・`TextEngine`）、Web フォント予算（8 MiB）、画像 ID、`ScrollTileCache`（親タブに 1 つ、64–256 MiB 適応）、フレームピクセルバッファプール（タブ内最大 4 本 / 64 MiB、単体 256 MiB 上限。64 MiB 超は単体プールとして受け入れ、非表示タブは保持、リサイズで可視/非表示とも破棄、サスペンド/終了で破棄）、ブロッカーカウンタ、`EngineConfig`。子フレームごとのタイルキャッシュ、フル解像度バッファ、`RenderedFrame` は持たない。
- **フロー**: ルート文書のパース / 初期スタイル / レイアウト後、`sync_frames_after_layout`（`FrameTree::sync_with_dom`）がルート DOM と子 DOM の `frame` / `iframe` を文書順に走査してスロットを作成・再利用し、削除された owner のフレームを破棄する（深さ上限 8）。子は `FetchRequest::frame`（`ResourceType::Frame`）でタブワーカー上を逐次取得し、親 CSP `frame-src` → `child-src` → `default-src`、子の `frame-ancestors`、`X-Frame-Options`、`sandbox` を確認してから子スタイル / レイアウト（viewport = frame content rect、`zoom = 1.0`）/ display list を構築する。子の display list は `Arc<DisplayList>` で保持し、`expand_root_frames` が親の `DisplayItem::DrawFrame` を `PushClip` + `PushViewport` + `PushTransform` + 子 items へ再帰展開する（葉フレームは `DisplayItem::SubList(Arc::clone(...))` で共有、フレームなしルートはルートリストを move、非葉フレームは自身のリストを全 `DrawFrame` で `SubList` セグメントに分割して項目を move 再利用し、各セグメントと各 `DrawFrame` を開いている clip / transform / opacity / viewport / sticky / fixed マーカーの balanced なコピー（外側から内側の push、逆順の pop）でラップする。正確な出力項目数見積り、最大深さ 1024、展開上限 `min(256 * len + 16_384, 1_000_000)`、リスト末尾の未閉スコープは末尾で閉じる（描画結果不変）、深さ 0 の余剰 pop は balanced 区間間の verbatim バリア、種類不一致のスコープのみ項目単位 clone にフォールバックする）。展開後の項目数は再帰上限で有界化し、`build_overlay_display_list` は `SubList` を再帰する。親のラスタライザと親タイルキャッシュが 1 回だけ描画する。`LoadFinished` / `FrameReady` はトップレベルで 1 回だけ送出する。
- **更新・履歴・ライフサイクル**: 子スクロール / ペイント専用ホバー / 選択ドラッグと解除 / 子ローカル JS リアルムの要素スクロール / 子コントロール・キーボード・テキスト・ファイル編集は、入れ子フレーム content matrix・祖先/ルート transform・子ビューポートクリップを通して写像したフレーム矩形の部分 display list / タイル無効化を使い、それ以外のタイルキャッシュを保持する（`map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決、クリップ外の子矩形は `Rect::ZERO` でタイル保持、`apply_rect_composition`/`apply_child_rect_composition` がルート矩形 + 子変更を合流。非可逆/未解決 transform、欠落ジオメトリは全体フォールバック）。子ナビゲーション/ロード完了・子フラグメントスクロール・lazy ロード/trim・子/ルートフォーカス変更はルートのレイアウト/検索/ジオメトリが解決する場合に部分無効化し、JS・ルート DOM 変更 / 未解決ジオメトリ / `repaint_composed` フォールバック（限定済み）/ 非表示タブのフォーカス要求は `invalidate_frame_composition()` で親 display list・overlay layer・タイルキャッシュを全体リセットする。子ナビゲーションは同じ `FrameId` / owner を維持して `FrameDocument` を差し替え、トップレベル履歴を push しない近似（`SessionHistoryEntry.frames` / `TabSnapshot.frames` に `FrameHistoryEntry { name, index_path, url, scroll_x, scroll_y }` を最大 16 件保存）。`SuspendTab` はスナップショット後に `FrameTree` 全体を drop する。非表示 / Warm / Cold trim は子 display list（Cold は sheets / style_index も）を破棄し、オフスクリーン 10 秒で子 display list を破棄する。
- **子 JS（Phase 3）**: サイト JS 許可・`ALLOW_SCRIPTS`・予算が揃った子だけ独立した QuickJS リアルムを持つ（既定 0（無制限）、`javascript.frame_max_heap_mb` 正の値は 4〜8 MiB、最大 4 リアルム、子プール 16 MiB、タブ合計 `javascript.max_heap_mb` 既定 0（無制限、正の上限時のみ子プールを差し引いてルート上限を動的調整））。`js_host.rs` の `JsHost` / `HostWorld` と `frame_op` ブリッジ、`bootstrap.js` の WindowProxy / リモート DOM プロキシが同一オリジン API を提供し、クロスオリジンは `contentDocument === null` / `SecurityError` で隔離する。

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
    RecycleFrameBuffer { tab_id: TabId, pixels: Vec<u8> },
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

> `UiToEngine::RecycleFrameBuffer { tab_id, pixels: Vec<u8> }` は旧フレームのピクセルバッファをタブ内プールへ返却する（serde round-trip 対応、本番はプロセス内 std mpsc）。プールは最大 4 本 / 64 MiB 保持、単体 256 MiB（64 MiPixel RGBA8）上限で、64 MiB 超のバッファは単体プールとして受け入れ（より小さいバッファを evict、8K クラスを再利用）、空/4 非整列/容量超過を拒否し、厳密な長さ一致を要求、FIFO で eviction、古いバイト列をそのまま返す（呼び出し側が全上書き）。`PageEngine::recycle_frame_buffer` / `frame_pool_stats` を提供し、非表示タブはプールを保持（`set_visibility(false)` ではクリアしない）、リサイズで可視/非表示ともプールを破棄、`TabSlot::replace_frame` は旧フレームのバイト長が新フレームと一致する場合のみ recycle、CloseTab / SuspendTab / trim_memory で破棄、プールバイト数は `memory_stats().other_bytes` に計上、worker は recycled コマンド数を数え、recycle はイベントを出さない。`SessionHistoryEntry` と `TabSnapshot` に `frames: Vec<FrameHistoryEntry>` を `#[serde(default)]` で追加し、`LoadFailed.security` / `LoadFinished.same_document` / `CopyText` 等の既存 IPC で UI と連携する。

---

## 5. エラー処理とクラッシュ耐性

- **エンジンクレートのパニック禁止方針**:
  - 外部入力（壊れた HTML、不正な CSS、異常な UTF-8、巨大な画像サイズ）に対して `.unwrap()` / `.expect()` を禁止する。
  - タブワーカーの境界で `std::panic::catch_unwind` を設置し、万が一特定タブのレイアウトやパースでパニックが発生してもブラウザ全体が落ちず、該当タブのみ「タブがクラッシュしました（再読み込みボタン）」エラー画面にフォールバックする。
- **フレームの失敗と劣化**:
  - フレームの取得失敗・ブロック・CSP / XFO 拒否・サイズ / ノード / ボックス / display list 上限超過・深さ / 件数上限・タイムアウトは `FrameFailure`（`Network` / `Blocked` / `Csp` / `XFrameOptions` / `TooLarge` / `NodeCap` / `BoxCap` / `DepthCap` / `CountCap` / `Timeout` / `Unsupported`）として placeholder を描画し、親ページと他フレームを継続する。パニックはタブ境界の `catch_unwind` で隔離する。
- **メモリ統計の可視化**:
  - 各サブシステム（DOM Arena、Style、Layout、画像キャッシュ、グリフキャッシュ、HTTP キャッシュ、ブロッカー）が自身の推定メモリ使用量を返すトレイト `MemoryUsage { fn estimated_bytes(&self) -> usize; }` を実装する。
  - `PageEngine::memory_stats()` は子フレームの DOM / style / layout / display list / JS を既存カテゴリへ合算し、`TabMemoryStats` の `frame_count: u32` と `frame_overhead_bytes: usize`（`FrameDocument::estimated_bytes()` / `overhead_bytes()` のフレーム構造体・URL・stylesheet キャッシュ等）を追加する（`#[serde(default)]`）。`about:memory` に "Frames" / "Frame metadata" 行を表示し、`Rasterizer` キャッシュはタブで 1 回だけ計上する。フレームバッファプールのバイト数は `other_bytes` に含める。
  - `about:memory` ページで内訳を常時確認でき、メモリ回帰テストやサスペンド判断に利用する。

---

## 6. メディア再生（Phase 1, ADR-0009）

- **責務分離**: `browser-common::media` は OS/エンジン非依存のデータ（`MediaKind`, `MediaCapabilities`, `MediaCommand`, `MediaEventKind`）のみを持ち、`UiToEngine::MediaEvent` / `EngineToUi::MediaCommand` / `EngineToUi::MediaLayout` で UI とタブエンジン間をメッセージパッシングする。`browser-platform::media::MediaService` が macOS の AVFoundation（`AVPlayer`/`AVPlayerItem`/`AVPlayerLayer`）をメインスレッドで所有し、`browser-engine::media` が要素状態・ソース選択・イベント・レイアウト矩形を管理する。`browser-js` は `DomHostBridge` の `media_*` メソッド経由で状態を読み書きするだけで AVFoundation に触れない。
- **スレッドモデル**: タブエンジン（`TabWorker` スレッド）は `EngineToUi::MediaCommand` を送る。`browser-app` のメインスレッドが `MediaService::command()` を実行し、`about_to_wait` で `poll()`（再生中は約 60 ms 間隔、`has_active_media()` が false なら停止）して `UiToEngine::MediaEvent` を該当タブへ返す。`AVPlayerLayer` は winit の `NSView` ルートレイヤーに追加したコンテナ `CALayer`（ページ矩形、`masksToBounds`）の sublayer で、エンジンが送る `MediaLayout`（ページビューポート相対の論理 px）に一致するよう配置する。タブ非アクティブ・ビューポート外・未準備・エラー時は非表示にする。
- **描画経路**: ネイティブ `AVPlayerLayer` オーバーレイ（`ResizeAspect`）を採用し、フレームの CPU コピー/再ラスタライズを避ける。音声は `AVPlayer` が直接出力する。`<video>` は置換要素（既定 300x150、メタデータで `videoWidth/videoHeight` に更新、`poster` は既存画像パイプラインで描画）、`<audio>` は UA CSS で非表示（視覚コントロールなし）。`<video controls>` クリックは再生/一時停止をトグルする。
- **制限**: WebM/VP9/AV1/Ogg/Opus・DRM は非対応で、`canPlayType()` は `""`、ソース選択はスキップまたは `MEDIA_ERR_SRC_NOT_SUPPORTED` (4) を返す。オーバーレイは CSS transform/clip/overflow/z-index の完全な追従はしない。メディア取得は AVFoundation が直接行うためブラウザのブロッカー/Cookie/CSP/CORS は適用されない（`file:`/`http:`/`https:` のみ許可）。子フレーム内のメディアは未対応。詳細は [ADR-0009](./adr/0009-media-playback.md)。

## 6.1 MSE（MediaSource / SourceBuffer, Phase 2b, ADR-0010）

- **エンジン**: `browser-engine/src/mse.rs` が `MediaSource`/`SourceBuffer` 状態と fMP4 パーサ（`ftyp`/`moov` init、`moof`/`mdat` フラグメント、`tfhd`/`tfdt`/`trun`/`mdhd`/`mvhd`/`trex`）を所有し、任意のチャンク分割 append を処理する。`MediaSource.isTypeSupported()` は `MediaCapabilities::is_mse_type_supported()` で H.264（`avc1.*`/`avc3.*`）と AAC（`mp4a.40.*`）の fMP4 のみ受理する。
- **IPC**: `browser-common::media` に `MseStreamKind { Muxed, Video, Audio }`、`MediaCommand::{MseLoad, MseInit, MseAppend, MseEnd, MseRemove}`、`MediaEventKind::DurationChanged` を追加。`video.src = URL.createObjectURL(mediaSource)` の `blob:` URL は `MediaElementState.mse_source` に接続し、既存のメディア状態機械・イベント・`MediaLayout` を使う。
- **プラットフォーム**: `MediaService` が `127.0.0.1:0` のループバック HTTP サーバーで HLS を配信する。muxed/video-only/audio-only は単一 media playlist（`EXT-X-MAP` + `EXTINF`）、別 video+audio SourceBuffer は `master.m3u8`（audio rendition + video stream）を使う。`AVPlayerItem` は最初のセグメント到着時に遅延生成し、レイアウト変更時は現在時刻を保って差し替える。`MseEnd` で `EXT-X-ENDLIST` を付与する。詳細と制限は [ADR-0010](./adr/0010-mse-media-source.md)。

---

## 7. ストリーミング fetch / ReadableStream（Phase 2 前半）

- **ネットワーク**: `browser-net/src/stream.rs` の `NetClient::start_stream(req, sink) -> StreamControl` が、既存の `open_stream` パイプライン（ブロッカー・Cookie・HTTPS-First・リダイレクト・CORS プリフライト/検証）を再利用して `Headers` → `Chunk` → `End` / `Error` を通知する。identity 本文は hyper のフレーム単位で逐次配信し、gzip/deflate/br は専用 `browser-net-decode` スレッドで有界チャネル越しに展開する。初期 4 permit + JS の `pull()` によるバックプレッシャ、`StreamControl::cancel()` と要求元 `CancellationToken` のリンク、`ActiveStream` の `Drop`（ナビゲーション・サスペンド・クローズ・クラッシュ復旧）による解放、`max_response_bytes` / `max_decompressed_bytes` 上限を備える。既存の `fetch_blocking` は XHR・モジュール・子フレーム向けに残る。
- **JS / イベントループ**: `DomHostBridge` の `streaming_fetch_supported` / `fetch_start` / `stream_pull` / `stream_cancel` と `JsEngine::stream_event` を境界に、`browser-js` は `Response.body` の `ReadableStream`、`fetch` Promise、`AbortController`、`TextDecoder {stream:true}` を提供する。ネットワークコールバックは `browser-engine/src/stream.rs` の `StreamQueue` にイベントを積み、合流させた `UiToEngine::StreamWake` でタブワーカーを起こす。ワーカーは `PageEngine::pump_stream_events()` で QuickJS フックへ配送し、microtask/timer を回して `await` を進める。`fetch_start` は既存 `fetch` と同じ URL/CSP/CORS 検証とページキャンセルトークン伝播を行う。
- **範囲と制限**: ルート文書の QuickJS のみがストリーミング経路を使い、子フレーム・非 JS・MockHost はブロッキング経路にフォールバックする。`ReadableStream` は default reader のみ（BYOB なし）、未読 `tee()` 分岐はバッファされ、GC 連動の自動キャンセル・リクエスト本文ストリーミング・共有 HTTP キャッシュ経由のストリーミングは未対応。MSE は §6.1（ADR-0010）で実装済みだが、YouTube の SABR 再生の完全動作は残ギャップによる（`docs/09` §6.14）。詳細は `docs/09` §6.13。
