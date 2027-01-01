# 07. 永続化（ストレージ）＆セキュリティモデル設計

## 1. OS 準拠のディレクトリ配置（`browser-platform`）

設定・データ・キャッシュを OS 標準規約に従って分離配置する（`directories` クレートまたは `browser-platform` の明示実装）。

| 用途 | Linux (XDG Base Directory) | macOS (Apple Standard) | 将来 Windows |
| --- | --- | --- | --- |
| **設定 (`config`)** | `$XDG_CONFIG_HOME/browser/` (`~/.config/browser/`) | `~/Library/Application Support/browser/` | `%APPDATA%\browser\config\` |
| **永続データ (`data`)** | `$XDG_DATA_HOME/browser/` (`~/.local/share/browser/`) | `~/Library/Application Support/browser/` | `%APPDATA%\browser\data\` |
| **キャッシュ (`cache`)** | `$XDG_CACHE_HOME/browser/` (`~/.cache/browser/`) | `~/Library/Caches/browser/` | `%LOCALAPPDATA%\browser\cache\` |

### ファイルレイアウト
- `<config>/config.toml`: 人間が編集可能な設定ファイル
- `<data>/browser.sqlite3`: ブックマーク、履歴、ダウンロード履歴、永続 Cookie、サイト別設定
- `<data>/filters/`: ダウンロード・更新された広告フィルタリスト
- `<cache>/http/`: L2 ディスク HTTP キャッシュ
- `<cache>/blocker-index.bin`: コンパイル済み広告ブロッカー高速ロード用キャッシュ

---

## 2. 設定ファイル仕様（`config.toml`）

```toml
[general]
homepage = "about:newtab"
restore_session = true # 次回起動時に前回タブをサスペンド状態で遅延復元
search_engine_url = "https://html.duckduckgo.com/html/?q={query}"
download_dir = "" # 空なら OS 標準の Downloads ディレクトリ
theme = "system"  # "system" | "light" | "dark"
load_web_fonts = true # デフォルト ON（@font-face の WOFF1/WOFF2/TTF/OTF と local() を読み込み。false でシステムフォントのみ）
user_agent = "" # 空なら組み込みの Chrome 互換 UA。HTTP と navigator.userAgent に反映

[memory]
soft_limit_mb = 256
tab_warm_trim_after_secs = 10
tab_suspend_after_secs = 300
suspend_pinned_tabs = false
http_memory_cache_mb = 16
http_disk_cache_mb = 128
image_cache_mb = 32
glyph_cache_mb = 8
web_font_cache_mb = 8

[blocker]
enabled = true
cosmetic_filtering = true
block_third_party_cookies = true
auto_update_days = 7
# 外部取得（リポジトリ非同梱・ライセンス分離）
filter_list_urls = [
    "https://easylist.to/easylist/easylist.txt",
    "https://easylist.to/easylist/easyprivacy.txt",
]

[javascript]
mode = "allowlist" # "disabled" | "allowlist" | "enabled"（デフォルト allowlist で最小メモリ）
max_heap_mb = 0 # ルート JS ヒープ上限（MiB）。既定 0 = 無制限（正の値で上限）
max_execution_ms = 2000 # 1 ターンの基本 Watchdog（+ 512B あたり 1ms、上限 8 秒）
frame_max_heap_mb = 0 # 子フレーム 1 つの QuickJS ヒープ上限（0 = 無制限、正の値は 4〜8 MiB に clamp。タブ合計は max_heap_mb）

[privacy]
https_first = true
https_first_exempt_local = true # localhost / 127.0.0.1 / ::1 / RFC1918 プライベートIPは HTTP 警告除外
send_dnt = true
clear_history_on_exit = false
```

---

## 3. SQLite スキーマ設計（`browser-storage`）

- `rusqlite`（`bundled` オプションによりシステム SQLite バージョン差異を排除）を使用。
- 接続初期化時に `PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;` を設定し、読み書き並行性とクラッシュ耐性を確保する。
- **全クエリで必ずプリペアドステートメント（パラメータバインド）を使用**し、SQL インジェクションを構造的に排除する。
- スキーマバージョンは `PRAGMA user_version` で管理し、前方マイグレーションを実装する。

```sql
-- 1. ブックマーク
CREATE TABLE IF NOT EXISTS bookmarks (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    url         TEXT NOT NULL UNIQUE,
    title       TEXT NOT NULL,
    folder      TEXT NOT NULL DEFAULT '',
    tags        TEXT NOT NULL DEFAULT '', -- カンマ区切り
    created_at  INTEGER NOT NULL,         -- Unix epoch seconds
    updated_at  INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_bookmarks_folder ON bookmarks(folder);

-- 2. 閲覧履歴
CREATE TABLE IF NOT EXISTS history (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    url             TEXT NOT NULL UNIQUE,
    title           TEXT NOT NULL DEFAULT '',
    visit_count     INTEGER NOT NULL DEFAULT 1,
    last_visited_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_history_last_visited ON history(last_visited_at DESC);

-- Omnibox 高速補完用 FTS5 仮想テーブル
CREATE VIRTUAL TABLE IF NOT EXISTS history_fts USING fts5(
    url,
    title,
    content='history',
    content_rowid='id',
    tokenize='unicode61'
);

-- 3. ダウンロード履歴
CREATE TABLE IF NOT EXISTS downloads (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    url             TEXT NOT NULL,
    file_path       TEXT NOT NULL,
    mime_type       TEXT NOT NULL DEFAULT '',
    total_bytes     INTEGER,              -- NULL if unknown
    received_bytes  INTEGER NOT NULL DEFAULT 0,
    status          TEXT NOT NULL,        -- 'in_progress' | 'completed' | 'cancelled' | 'failed'
    error_message   TEXT,
    started_at      INTEGER NOT NULL,
    finished_at     INTEGER
);
CREATE INDEX IF NOT EXISTS idx_downloads_started ON downloads(started_at DESC);

-- 4. 永続 Cookie
CREATE TABLE IF NOT EXISTS cookies (
    host        TEXT NOT NULL,
    path        TEXT NOT NULL,
    name        TEXT NOT NULL,
    value       TEXT NOT NULL,
    expires_at  INTEGER,                  -- Unix epoch seconds
    secure      INTEGER NOT NULL DEFAULT 0,
    http_only   INTEGER NOT NULL DEFAULT 0,
    same_site   TEXT NOT NULL DEFAULT 'Lax',
    PRIMARY KEY (host, path, name)
);

-- 5. サイト（オリジン/ホスト）別設定
CREATE TABLE IF NOT EXISTS site_settings (
    host                TEXT PRIMARY KEY,
    blocker_enabled     INTEGER,          -- NULL=グローバル設定に従う, 0=無効, 1=有効
    js_enabled          INTEGER,          -- NULL=グローバル設定に従う, 0=無効, 1=有効
    zoom_level          REAL NOT NULL DEFAULT 1.0,
    updated_at          INTEGER NOT NULL
);

-- 6. セッション復元用タブスナップショット（Lazy Session Restore）
CREATE TABLE IF NOT EXISTS session_tabs (
    position            INTEGER PRIMARY KEY, -- タブバー上の並び順 (0..N-1)
    url                 TEXT NOT NULL,
    title               TEXT NOT NULL DEFAULT '',
    pinned              INTEGER NOT NULL DEFAULT 0,
    is_active           INTEGER NOT NULL DEFAULT 0,
    scroll_x            REAL NOT NULL DEFAULT 0.0,
    scroll_y            REAL NOT NULL DEFAULT 0.0,
    zoom_level          REAL NOT NULL DEFAULT 1.0,
    history_json        TEXT NOT NULL DEFAULT '[]', -- セッション履歴スタック + index
    form_drafts_json    TEXT NOT NULL DEFAULT '[]', -- 非パスワードフォームのみ
    updated_at          INTEGER NOT NULL
);
```

- フレームの履歴・スナップショットは既存カラムに JSON として格納する: `SessionHistoryEntry.frames` と `TabSnapshot.frames` は `FrameHistoryEntry { name, index_path, url, scroll_x, scroll_y }` を最大 16 件保持し（URL は 2 KiB で切詰め）、`history_json` / セッション保存へそのまま含める。子 DOM や子フォーム入力は保存せず、パスワードも既存方針どおり保存しない。

---

## 4. セキュリティ＆プライバシーモデル

ブラウザはインターネット上の完全に信頼できない入力（悪意ある HTML/CSS/画像/JS）を直接処理する高リスクなソフトウェアである。以下の多層防御を設計初期から組み込む。

### 4.1 メモリ安全性
- コアエンジンクレート（`browser-common`, `browser-dom`, `browser-html`, `browser-css`, `browser-layout`, `browser-blocker`, `browser-net`）の先頭に **`#![forbid(unsafe_code)]`** を宣言する。
- `unsafe` が必要となり得る箇所は OS API 連携（`browser-platform`）や将来的な FFI に厳格隔離する。

### 4.2 リソース上限・DoS 防御（悪意あるページ対策）

| 攻撃ベクトル | 防御上限（デフォルト） | 超過時の挙動 |
| --- | --- | --- |
| 巨大な HTML レスポンス | 32 MB | 読み込み中断＋エラー表示 |
| 極端な HTML ネスト（スタック破壊） | 深度 512 / ノード数 500,000 | 深度制限を超えた要素は親を平坦化 |
| 巨大な CSS / `@import` 循環 | CSS 10 MB / `@import` 深度 8 / ルール数 100,000 | 超過分をスキップ |
| CSS `var()` 循環参照 | 展開深度 32 | 無効値としてフォールバック |
| Web フォント（WOFF2） | 展開後上限 8 MiB（`memory.web_font_cache_mb`） | ヘッダの `totalSfntSize` を展開前に検証し、超過はデコード拒否 |
| 画像デコンプレッションボム | 展開後 64 MB / 辺長 16,384 px | ヘッダ検査時点でデコード拒否（プレースホルダ表示） |
| HTTP 圧縮ボム（gzip/br） | 展開後上限 64 MB | ストリーム即時中断 |
| リダイレクトループ | 最大 10 回 | 読み込みエラー |
| JS 無限ループ / メモリ枯渇 | 基本 2000 ms + ソース比例予算（512B あたり 1ms、上限 8 秒）/ 256 MiB ヒープ（`javascript.max_heap_mb`） | Watchdog でスクリプト中断。同一ロードで 3 回タイムアウトまたは OOM で JS を無効化。明示的な正のヒープ上限時のみ、使用量が上限の 85% に達したら GC 後にそのロードの JS を停止して描画済み DOM を保持（既定 0 = 無制限・ガードなし）。1 ms 超の OS スケジューリング停止は実行時間から差し引く |
| 子フレーム数 / ネスト深さ | 16 既定 / 32 ハード、深さ 8（root=0） | 超過分は `Failed(CountCap)` / `Failed(DepthCap)` placeholder |
| フレーム HTML / `srcdoc` / 合計 | 8 MiB/フレーム、1 MiB `srcdoc`、合計 16 MiB | 超過フレームは `Failed(TooLarge)` placeholder（`FrameBudget` で clamp） |
| フレーム DOM / レイアウト / display list | 子 1 フレーム 100k、子合計 250k（展開後 display list を含む） | 超過フレームは placeholder。ルートは既存上限（500k / 500k / 深さ 512）を維持 |
| フレーム eager ロード / オフスクリーン | 8 秒締切 / 10 秒で display list 破棄 | 締切超過は `Failed(Timeout)` placeholder。再可視化時に子 display list を再構築 |
| 子フレーム JS | 子 1 つ 0 = 無制限既定（`javascript.frame_max_heap_mb` 正の値は 4〜8 MiB）、最大 4 リアルム、子プール 16 MiB、タブ合計 0 = 無制限既定（正の値で上限） | 子リアルムは 3 回タイムアウトまたは OOM でその子のみ無効化（ルートは継続）。1 tick の子 JS は 16 ms 上限。サイト JS 無効・`allow-scripts` なし・予算超過は静的表示 |
| Canvas 2D ピクセルコミット | 展開後 64 MiB / 辺長 16,384 px（base64 経由） | 上限超過はコミット拒否（描画されない）。`toDataURL` / `toBlob` も同じ上限 |
| CORS プリフライトキャッシュ | 256 エントリ / `Access-Control-Max-Age` は最大 7,200 秒 | 期限切れ・上限超過分は破棄。資格情報モード別にキーを分離 |

### 4.3 ネットワーク＆Web セキュリティ
- **TLS 検証厳格化**: 証明書検証の無効化を一切許可しない。自己署名・期限切れ証明書は明確な警告エラーページを表示して接続をブロックする。
- **HTTPS-First モード（デフォルト有効）**: スキーム省略時や `http://` 接続時はまず `https://` へのアップグレードを試行し、不可の場合のみ明示的な警告付きまたはフォールバックで `http://` を開く。ただし `localhost`、`127.0.0.1`、`::1`、`*.localhost` および RFC 1918 プライベート IP 帯（`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`）はローカル開発・LAN 用途のため警告なしで `http://` を許可する（`https_first_exempt_local = true`）。
- **オリジン分離（Same-Origin Policy）**:
  - `http://` / `https://` のドキュメントから `file://` リソースや `about:` 内部ページへの参照・遷移・fetch を全面禁止する。
  - `fetch` / Cookie / `localStorage` は `(scheme, host, port)` のオリジン単位で厳密に分離する。`fetch` / `XMLHttpRequest` / ES modules のクロスオリジン取得は `browser-net` の CORS 実装で処理する（`CorsRequest` の `Cors` / `NoCors` / `SameOrigin` と `Omit` / `SameOrigin` / `Include`、プリフライト、ACAO / ACAC / ACAM / ACAH、リダイレクト各ホップ、公開ヘッダフィルタ、opaque no-cors）。CORS レスポンスは現時点では共有 HTTP キャッシュをバイパスする。
  - `document.cookie` は `NetClient` の単一 `CookieJar` をネットワークと共有する。`HttpOnly` Cookie はスクリプトから不可視・作成不可で、非セッション Cookie は SQLite へ永続化、セッション Cookie はメモリのみ、`SameSite=None` は `Secure` 必須。公開サフィックスリストは限定的である。
  - インライン `<svg>` の resvg デコードには文書 CSS・登録済み Web フォントを渡さず、外部 href 解決も無効化する。
- **フレームのオリジン / sandbox / 隔離**:
  - `FrameOrigin` は `origin_of(url)` の tuple origin、`about:blank` / `about:srcdoc` は親の origin を継承、`data:` は opaque、`sandbox` で `ALLOW_SAME_ORIGIN` がなければ opaque origin とする。opaque origin のフレームは親 DOM アクセス・同一オリジンストレージ・`localStorage` / `sessionStorage`・`document.cookie` を拒否する。
  - `SandboxFlags`（`browser-common/src/security.rs`）は `ALLOW_SCRIPTS` / `ALLOW_SAME_ORIGIN` / `ALLOW_FORMS` / `ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION` の 4 フラグのみ実装する。未知トークンは無視し、`allow-scripts` + `allow-same-origin` の併用は仕様どおり許可するがサンドボックスを実質無効化し得る。`allow-forms` なしの送信と、`allow-top-navigation-by-user-activation` なし / ユーザー操作なしの `_top` / `_parent` / 祖先ターゲット遷移を拒否する。
  - クロスオリジンフレームの DOM は公開せず、`contentDocument === null`、`contentWindow.document` / `location.href` / 子の `parent.document` は `SecurityError` とする。`postMessage` / `message` は `targetOrigin` を検証し、`source` に WindowProxy を設定する。同一オリジンのリモート DOM プロキシは必要サーフェスのみで、任意のクロスリアルムグローバル共有・クロスリアルムイベントリスナー・共有 `sessionStorage` は未実装。
  - フレーム取得は `ResourceType::Frame`、`source_url = 親文書 URL`、`referrer = 親 URL` で共有 `NetClient` を通し、`web_to_local_blocked` により `http(s)` から `file:` / `about:` へのフレーム取得を拒否する（`about:blank` / `about:srcdoc` のローカル生成は例外）。`referrerpolicy=no-referrer` は `referrer` と `source_url` の両方を抑制し、サードパーティ Cookie ブロック / ブロッカーの source 分類は対象 URL にフォールバックする。
  - 子フレームの `fetch` / XHR / モジュールは子文書の origin で既存 CORS を通し、`document.cookie` は共有 Cookie ジャーを使う（opaque origin は拒否）。
- **基本 CSP（Content-Security-Policy）強制**:
  - レスポンスヘッダの `Content-Security-Policy` の主要ディレクティブ（`default-src`, `script-src`, `style-src`, `img-src`, `connect-src`, `font-src`, `frame-src`, `child-src`, `frame-ancestors`）を解析・適用する。子フレーム取得は親 CSP の `frame-src` → `child-src` → `default-src` を取得前に評価し、`srcdoc` は親 CSP を継承する。
- **X-Frame-Options**:
  - `browser-net/src/xfo.rs` の `XFrameOptions` / `x_frame_options_allows` が `DENY`（全埋め込み拒否）と `SAMEORIGIN`（全祖先が同一オリジンのみ許可）を評価する。未知値と `ALLOW-FROM` は無視する。子応答の `frame-ancestors` と XFO を祖先チェーン全体に対して強制し、拒否時は `Failed(Csp)` / `Failed(XFrameOptions)` placeholder とする（トップレベルナビゲーションには適用しない）。
- **Cookie ファイル権限**:
  - Linux / macOS で `browser.sqlite3` 作成時にファイルパーミッションを `0600`（所有者のみ読み書き可）に設定する。
  - 永続 Cookie は SQLite の `cookies` テーブルに保存し、ページ JS の `document.cookie` で設定した非セッション Cookie も同じ経路で永続化する（`HttpOnly` はスクリプトから除外、セッション Cookie はメモリのみ）。

### 4.4 将来のマルチプロセス・サンドボックス拡張計画（v2 視野）
v1 では単一バイナリ・マルチスレッド構成で最速の実用化と最小メモリ（プロセス複製オーバーヘッド回避）を優先するが、`UiToEngine` / `EngineToUi` がすでにシリアライズ可能なチャネル境界となっているため、v2 以降で以下へ移行可能な設計とする。フレームも現状はタブワーカー内の `FrameDocument` であり、フレームごとのプロセス分離・タイルキャッシュは持たない（`FrameId` とシリアライズ境界で移行余地を残す）：
- タブエンジンを子プロセス（`--type=renderer`）として起動し、Unix Domain Socket / 共有メモリ（フレーム受渡し）で IPC 通信。
- Linux: `seccomp-bpf` + User/Network Namespace によるファイルシステム・ネットワーク遮断。
- macOS: Seatbelt サンドボックスプロファイルによる制限。
