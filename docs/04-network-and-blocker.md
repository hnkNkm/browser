# 04. ネットワーク層・広告ブロッカー・ダウンロード設計

本ブラウザの「軽量性」はレンダリングエンジン単体だけでは達成できない。現代の Web ページにおける帯域・CPU・RAM 消費の大きな割合はサードパーティの広告・トラッキングスクリプトおよび重複通信である。本章では `browser-net` と `browser-blocker` の連携設計を定義する。

---

## 1. ネットワークパイプライン（`browser-net`）

### 1.1 リクエスト処理フロー

```mermaid
flowchart LR
    Req["ResourceRequest (TabId, Url, Type, Origin)"] --> Scheme{"Scheme Check"}
    Scheme -->|"about:"| About["Internal Page Generator"]
    Scheme -->|"file:"| File["Local File Loader (Origin-restricted)"]
    Scheme -->|"http / https"| Block["Ad & Tracker Blocker Check"]
    Block -->|"Blocked"| BlockResp["Immediate Blocked Error (0 bytes net I/O)"]
    Block -->|"Allowed"| Cache{"HTTP Cache Lookup"}
    Cache -->|"Fresh Hit"| Resp["ResourceResponse"]
    Cache -->|"Stale / Miss"| Cookie["Attach Cookies (SameSite/Secure)"]
    Cookie --> Http["HTTP/1.1 & HTTP/2 + rustls"]
    Http --> Decomp["Decompress (br / gzip / deflate)"]
    Decomp --> StoreCache["Store Cookie & Cache (RFC 9111)"]
    StoreCache --> Resp
```

### 1.2 対応プロトコル・機能
- **HTTP/1.1 & HTTP/2**: `hyper` + `hyper-util` + `tokio` + `rustls`（OpenSSL 等の外部 C 依存を避け、Linux / macOS で一貫したビルド・メモリ安全 TLS 1.2/1.3 を実現）。
- **ルート証明書**: `rustls-native-certs`（OS 信頼ストア優先）+ `webpki-roots` フォールバック。
- **圧縮**: `Accept-Encoding: gzip, deflate, br` を標準送信し、ストリーミング展開する（展開サイズ爆弾対策としてレスポンス上限チェックを必須とする）。
- **コネクションプール**: ホストごとの keep-alive 接続再利用（アイドル 30 秒でクローズ、全体最大接続数 64）。
- **リダイレクト**: 301/302/303/307/308 を自動追従（最大 10 ホップ、ループ検知、POST→GET 変換規則準拠、`http(s)://` から `file://` へのリダイレクトは禁止）。
- **キャンセル伝播**: タブが遷移・停止・クローズ・サスペンドされた場合、`CancellationToken` で進行中の全サブリソース通信を即座に中断する。
- **User-Agent**: 標準的な Chrome 互換 UA（`Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36`）を既定値とし、サイトがレガシー/ボット向け HTML ではなく通常の HTML/JS バンドルを返すようにする（OS の詳細バージョンは露出しない）。`[general] user_agent` で上書き可能で、HTTP リクエストと JS の `navigator.userAgent` の双方に反映する。

### 1.3 HTTP キャッシュ（メモリ + ディスク 2 層 LRU）
サスペンドしたタブを高速復元するため、キャッシュ設計は極めて重要である。
- **L1（メモリキャッシュ）**: 上限 **16 MB**。最近アクセスした HTML / CSS / 小画像（1 MB 未満）を圧縮または原データで保持。
- **L2（ディスクキャッシュ）**: 上限 **128 MB**（設定変更可）。キャッシュディレクトリ内にハッシュキーのメタデータ + ボディファイル（または SQLite blob / 専用キャッシュインデックス）として保存。
- **キャッシュ制御**: `Cache-Control`（`no-store`, `no-cache`, `max-age`, `must-revalidate`, `immutable`）、`ETag` / `If-None-Match`、`Last-Modified` / `If-Modified-Since` の条件付き検証（304 Not Modified）を実装。

### 1.4 Cookie ストア
- RFC 6265 準拠のドメイン・パスマッチング、`Secure`, `HttpOnly`, `SameSite`（デフォルト `Lax`）、`Max-Age` / `Expires` を処理する。
- セッション Cookie はメモリのみ、永続 Cookie は `browser-storage` の SQLite に保存する。
- サードパーティ Cookie は **デフォルトブロック**（設定で変更可能）とし、プライバシー保護と余計なトラッキング抑止を両立する。

---

## 2. 組み込み広告・トラッカーブロッカー（`browser-blocker`）

### 2.1 目的と基本方針
- EasyList / EasyPrivacy / uBlock Origin 互換のフィルタ構文サブセットをネイティブ Rust で解析・実行する。
- **Pre-request ブロック**: DNS 解決や TLS ハンドシェイクの前に遮断するため、メモリ・CPU・通信量のすべてを節約できる。
- **Cosmetic フィルタリング**: 広告枠の空スペースを消すため、対象ドメインに一致する CSS セレクタ（`##.ad-slot` 等）を抽出し、タブの `browser-css` カスケードへ `display: none !important;` として注入する。

### 2.2 サポートするフィルタ構文（v1 サブセット）

| 構文 | 例 | 意味 |
| --- | --- | --- |
| ドメインアンカー | `\|\|doubleclick.net^` | ドメインおよび全サブドメインへのリクエストをブロック |
| URL 部分一致 / ワイルドカード | `/ads/banner_*.js` | パス部分一致 |
| 例外ルール | `@@\|\|example.com/safe.js` | ブロックルールを上書きして許可 |
| オプション指定 | `$third-party`, `$~third-party`, `$script`, `$image`, `$stylesheet`, `$xmlhttprequest`, `$domain=a.com\|~b.com` | コンテキスト条件付きブロック |
| コスメティック非表示 | `##.sponsored-box`, `example.com##.promo` | 要素の CSS 非表示（`#@#` で例外） |
| コメント / 無視 | `! ...`, `[Adblock Plus 2.0]` | 無視 |

### 2.3 低メモリ・高速マッチング設計（目標: < 50 μs / < 15 MB）

素朴に数万ルールの正規表現を線形走査すると CPU が破綻する。以下 3 層のインデックス構造を採用する：

```rust
pub struct BlockerEngine {
    /// 1. ホスト名完全/サフィックス一致用（`||domain.com^` 系の約70%をここで O(label_count) 判定）
    domain_trie: DomainSuffixTrie,
    /// 2. 汎用URLルール用トークン転置インデックス（URLを3文字以上の英数トークンに分解し候補ルールを絞り込む）
    token_index: HashMap<u32, SmallVec<[RuleId; 4]>>,
    /// 3. 例外ルール（`@@`）専用インデックス
    exception_engine: Box<RuleBucket>,
    /// 4. ルール本体（コンパクト配列）
    rules: Vec<CompiledRule>,
    /// 5. コスメティックルール（汎用 + ドメイン別）
    cosmetic_generic: Vec<String>,
    cosmetic_by_domain: HashMap<String, Vec<String>>,
    /// 6. ユーザ許可リスト（サイト単位でブロッカー無効化）
    allowlisted_hosts: HashSet<String>,
}
```

- **起動高速化＆ゼロコピーロード**:
  - フィルタテキストのパースには数十〜百 ms かかるため、初回コンパイル結果を `<cache>/blocker-index.bin` へ **フラット配列ベースの固定バイナリフォーマット** で書き出す。
  - 2 回目以降の起動時はバイナリをそのままロード（または `mmap` によるデマンドページング参照）し、**起動遅延 < 5 ms** かつ未使用ルールの物理メモリ常駐を最小化する。
- **フィルタ調達とライセンス分離（重要）**:
  - EasyList / EasyPrivacy 等の外部フィルタリストは GPLv3 / CC-BY-SA ライセンスであるため、**MIT OR Apache-2.0 のリポジトリ内には同梱しない**。
  - 初回起動時および週次バックグラウンド更新で、設定された公式 URL から自動ダウンロード＆コンパイルする。
  - オフライン環境・テスト環境向けのフォールバックとして、自社記述の極小 MIT ルールセット（数十件）のみを同梱する。

### 2.4 Blocker 公開インターフェース

```rust
pub struct RequestContext<'a> {
    pub url: &'a Url,
    pub source_url: &'a Url,        // 読み込み元ドキュメントの URL
    pub resource_type: ResourceType, // Document, Stylesheet, Script, Image, Font, Xhr, Other
}

pub enum BlockDecision {
    Allow,
    Block { rule_id: RuleId },
}

pub trait ContentBlocker: Send + Sync {
    fn check_request(&self, ctx: &RequestContext<'_>) -> BlockDecision;
    fn cosmetic_selectors_for(&self, host: &str) -> Vec<&str>;
    fn set_host_allowlisted(&mut self, host: &str, allow: bool);
}
```

---

## 3. ダウンロードマネージャ（`browser-net::download`）

### 3.1 ダウンロード開始トリガー
以下のいずれかでダウンロードを開始する：
1. レスポンスヘッダに `Content-Disposition: attachment` がある。
2. レスポンスの `Content-Type` がブラウザで直接描画できない種別（`application/octet-stream`, `application/zip`, `application/pdf` 等）である。
3. ユーザが `<a download>` リンクまたはコンテキストメニュー「リンク先を保存」を実行した。

### 3.2 安全かつ省メモリな保存設計
- **ストリーミング書き込み**: レスポンスボディを 64 KB チャンク単位で一時ファイル（`<filename>.part`）へ順次書き出し、メモリ上にファイル全体を溜め込まない。完了時に原子的にリネームする。
- **ファイル名サニタイズ（セキュリティ必須）**:
  - `Content-Disposition` や URL パスから抽出したファイル名から、パス区切り文字（`/`, `\`）、`..`、制御文字、NUL バイトを徹底除去し、必ず設定されたダウンロードディレクトリ配下（OS 標準の `~/Downloads` 等）にのみ書き込む（パストラバーサル防止）。
  - 同名ファイルが存在する場合は `file (1).ext`, `file (2).ext` のように自動連番する。
- **状態管理**:
  - `InProgress { received_bytes, total_bytes: Option<u64>, speed_bps }` / `Completed` / `Cancelled` / `Failed(String)` を UI へイベント通知し、`browser-storage` の `downloads` テーブルへ記録する。
