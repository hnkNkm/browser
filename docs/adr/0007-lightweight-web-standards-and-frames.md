# ADR-0007: 軽量 Web 標準準拠のフレーミング（frameset / frame / iframe ブラウジングコンテキスト）

- **ステータス**: Accepted（実装済み: Phase 1+2 `b904859`、Phase 3 `59f2e7b`）
- **日付**: 2026-12-28
- **関連**: [ADR-0001](./0001-full-scratch-rust-engine.md), [ADR-0002](./0002-arena-dom-and-tab-suspend.md), [ADR-0004](./0004-javascript-strategy.md), [ADR-0005](./0005-web-fonts.md), [ADR-0006](./0006-web-platform-dom-shadow-cors.md), `docs/01`〜`09`

## コンテキスト

対象サイト `https://abehiroshi.la.coocan.jp/` は Shift_JIS の古典的なフレームページで、`<frameset cols="18,82">` の下に `<frame src="menu.htm" name="left">` と `<frame src="top.htm" name="right">` を置く。本 ADR 策定時点の実装はフレームをブラウジングコンテキストとして扱わないため、このページは本文もメニューも表示できず、`target` 付きリンクやフォームも無視されていた。Phase 1+2（`b904859`）と Phase 3（`59f2e7b`）で以下を実装済み。

本 ADR 策定時点の標準との差分は以下の通り（現在はすべて解消済み）:

- **パーサ** (`crates/browser-html/src/treebuilder.rs`): `InsertionMode` は `InFrameset` / `AfterFrameset` / `AfterAfterFrameset` を持たない。`mode_after_head` は `<frameset>` を挿入した直後に `InBody` へ遷移し（:1557）、`<frame>` は void 要素として扱われない。`discover_iframe` は `src` を `ResourceType::Other` として記録する（:1205）。`noframes` は head/body で raw text になるが UA CSS で隠されない。
- **CSS / レイアウト**: `crates/browser-css/assets/ua.css` に `frameset` / `frame` / `noframes` の規則がない。`browser-layout` の `is_image_tag`（`util.rs:250`）と `is_leaf`（`state.rs:183`）は `iframe` / `frame` を置換要素として扱わず、frameset の `cols` / `rows` 分割も存在しない。`iframe` の既定 300×150 もない。
- **エンジン / セキュリティ**: 子文書のロード、`FrameTree`、子フレームのヒットテスト・スクロール・フォーカス・選択・検索、`target` 解決、フレーム URL の履歴・スナップショット、CSP `frame-src` / `child-src`、`X-Frame-Options`、`sandbox` が存在しない。`TabMemoryStats` / `about:memory` もフレームを集計しない。

**素朴な実装を採らない理由**: フレームごとに `PageEngine` を複製すると、フレームごとに OS スレッド（`TabWorker`）、`NetClient` の Tokio ランタイム、`Rasterizer`（画像 32 MiB・グリフ 8 MiB キャッシュ）、`ScrollTileCache`（64–256 MiB）、`RenderedFrame` を持つことになり、16 iframe のページでタブ 1 つが数百 MiB〜GiB を消費し得る。逆にオフスクリーンにフレームごとのフル解像度 RGBA バッファを持つ方式も、解像度×フレーム数でメモリが増え、親のタイルキャッシュと二重化する。**標準のセマンティクスは守りつつ、実行資源はタブ単位で共有し、子フレームは文書データだけを持つ**のが本 ADR の基本方針である。

## 決定

### 1. 設計原則

1. **標準準拠サブセット（Standards-First）**
   - WHATWG HTML のツリー構築モード `InFrameset` / `AfterFrameset` / `AfterAfterFrameset`、void 要素 `<frame>`、`<noframes>` の raw text と UA CSS 非表示、`<iframe>` の raw text フォールバックと `srcdoc` を実装する。
   - frameset は `cols` / `rows` の絶対長（裸の数値と `Npx`）・`%`・`*` / `N*`（重み付き）とフレーム境界（`border` / `frameborder` / `framespacing`）を解釈し、`frame` をセルへ配置する。トラック割当は Chrome 互換（fixed → percent → star、余剰は percent 優先で fixed へ再配分）で、全裸数値の `cols="18,82"` は 18% / 82% になる。
   - `iframe` は置換要素として扱い、既定 300×150 CSS px、`src` / `srcdoc` / `name` / `sandbox` / `loading` を解釈する。`<frame>` も置換リーフとする。
   - `target` は `_self` / `_parent` / `_top` / `_blank` / 名前付きを解決する。同一オリジンポリシー、CSP `frame-src` / `child-src` / `frame-ancestors`、`X-Frame-Options`、Cookie / CORS / Referrer は既存の共有 `NetClient` 経路で一貫して扱う。
2. **軽量ファースト**
   - **1 タブ = 1 ワーカースレッド**を維持し、フレーム用のスレッド・Tokio ランタイム・プロセスを追加しない。
   - **タブ単位で 1 つずつ共有**: `NetClient`（`PageEngine.net` の `Clone`。実体はアプリ全体の `Arc<Inner>` を共有）、`Storage`（`Arc<Mutex<Storage>>`）、`Rasterizer`（画像・グリフキャッシュと `TextEngine`）、`EngineConfig` / `Config`、JS ウォッチドッグ予算、スクロールタイルキャッシュ、ブロッカーカウンタ。
   - 子フレームの `FrameDocument` は **DOM / style / layout / display list / URL / title / security / CSP / stylesheet / image 参照 / ロード状態**だけを持ち、`PageEngine`・`NetClient`・`Storage`・`Rasterizer`・`ScrollTileCache`・`RenderedFrame` を持たない。
   - 子の display list は親の display list へ clip と transform（および viewport scope）付きで埋め込み、**親の `Rasterizer` と親の `ScrollTileCache` が 1 回だけラスタライズする**。フレームごとのタイルキャッシュやフルフレームピクセルバッファは持たない。
3. **有界メモリ**
   - フレーム数・深さ・HTML バイト数・DOM ノード数・レイアウトボックス数・display list 項目数・JS ヒープを明示的な上限で clamp する（§3 の表）。集計はタブ単位の `FrameBudget` で行い、上限超過時は該当フレームを無制限にパースせず placeholder に落とす。
   - `loading="lazy"` と可視性による遅延ロード、非表示タブ・オフスクリーンフレームの display list 破棄（Warm/Cold trim）、サスペンド時のフレーム全破棄を設計に含める。サスペンドスナップショットは既存目標 **< 200 KB/tab** を守り、フレームは URL マップ（最大 16 件）だけを保持する。
   - `TabMemoryStats` と `about:memory` にフレーム分を集計する（子の DOM/style/layout/display list は既存カテゴリへ合算し、フレーム数とメタデータを追加）。
4. **段階的劣化（Graceful Degradation）**
   - フレームの読み込み失敗・ブロック・CSP/XFO 拒否・サイズ/ノード/深さ上限超過・未対応機能では、クラッシュせず有界のエラー/placeholder（背景塗り＋枠＋短いメッセージ）をそのフレーム領域に描画する。親ページや他フレームは継続表示する。
   - フレームをサポートする UA として `<noframes>` は raw text としてパースし UA CSS で常に非表示にする（フレーム機能を無効化する設定は提供しない。`ParseOptions.frames_enabled=false` はパーサ単体の分岐のみ）。全フレームが失敗した場合も `<noframes>` の再パースは行わず、上限付き placeholder を優先する。
   - 子フレームのスクリプトは Phase 1〜2 では無効（`scripting_enabled=false`）とし、`<noscript>` を表示する。Phase 3 でサイト JS 許可・`ALLOW_SCRIPTS`・予算が揃った子に限り、有界な QuickJS リアルムを実装した。

### 2. アーキテクチャとデータフロー

#### 2.1 `FrameTree` / `FrameDocument`

新規モジュール `crates/browser-engine/src/frames.rs` に以下を置く（`FrameId` は `browser-common/src/ids.rs` に追加、`0` はルート予約）。**実装でもルート文書は従来どおり `PageEngine` のトップレベルフィールド（`dom` / `styles` / `layout` / `display_list` 等）に置き、`FrameDocument` への統合リファクタは未実施。** 子フレームだけを `FrameTree` が所有する。

```rust
pub struct FrameId(pub u32); // 0 = root

pub enum FrameOrigin {
    Tuple(String), // scheme://host[:port]
    Opaque,
}

pub struct FrameBudget {
    pub frames: usize,         // 既定 16 / ハード 32
    pub html_bytes: usize,     // 子合計 16 MiB
    pub dom_nodes: usize,      // 子合計 250k
    pub layout_boxes: usize,   // 子合計 250k
    pub display_items: usize,  // 展開後 250k
}

pub enum FrameLoadState {
    Pending,
    Loading { generation: u64 },
    Loaded,
    LazyDeferred,
    Failed(FrameFailure),
}

pub struct FrameTree {
    frames: FxHashMap<FrameId, FrameDocument>,
    root_children: Vec<FrameId>,      // ルート文書の直接の子（文書順）
    root_children_by_node: FxHashMap<NodeId, FrameId>, // ルート DOM の owner -> 子
    next_id: u32,
    budget: FrameBudget,
}

pub struct FrameDocument {
    pub id: FrameId,
    pub parent: Option<FrameId>,      // None = ルート直下
    pub owner_node: Option<NodeId>,   // 親 DOM 内の <frame>/<iframe>
    pub name: String,                 // name 属性（target 解決用）
    pub kind: FrameKind,              // Frame | Iframe | Srcdoc | AboutBlank
    pub sandbox: Option<SandboxFlags>,// None = sandbox 属性なし
    pub viewport: Size,               // 親 CSS px の content box（子の zoom は 1.0）
    pub scroll: Point,                // 子ビューポートのスクロール（未ズーム CSS px）
    pub url: Url,
    pub base_url: Url,
    pub origin: FrameOrigin,          // Tuple(String) | Opaque
    pub title: String,
    pub security: SecurityState,
    pub csp: Option<CspPolicy>,
    pub dom: DomTree,
    pub styles: StyleTree,
    pub sheets: Option<Vec<StyleSheet>>,
    pub style_index: Option<StyleIndex>,
    pub container_sizes: browser_css::ContainerSizeMap,
    pub layout: LayoutTree,
    pub display_list: DisplayList,    // zoom=1.0、座標は子ビューポート原点
    pub display_list_valid: bool,
    pub generation: u64,
    pub images: FxHashMap<NodeId, (ImageId, Size)>,
    pub url_images: FxHashMap<String, (ImageId, Size)>,
    pub failed_background_urls: FxHashSet<String>,
    pub external_css: Vec<(String, Origin, Option<String>)>,
    pub blocker_css: String,          // 子ホストの cosmetic CSS
    pub children: FxHashMap<NodeId, FrameId>, // この文書内の owner NodeId -> 子
    pub child_order: Vec<FrameId>,
    pub load: FrameLoadState,
    pub load_generation: u64,
    pub lazy: LazyState,              // Eager | Lazy { near_viewport: bool }
    pub last_visible: Option<Instant>,
    // 子文書内のインタラクション状態（§2.5）
    pub hover_chain: Vec<NodeId>,
    pub selection: Option<TextSelection>,
    pub focused: Option<NodeId>,
    pub pending_hover_generation: Option<u64>,
    // Phase 3（任意の子 JS リアルム）
    pub js: Option<Box<dyn JsEngine>>,
    pub js_enabled: bool,
    pub js_initialized: bool,
    pub js_disabled_for_load: bool,
    pub js_timeout_count: u32,
    pub timer_origin: Option<u64>,
    pub(crate) import_map: ImportMap,
    pub adopted_stylesheets: FxHashMap<NodeId, Vec<String>>,
    pub handled_scripts: FxHashSet<NodeId>,
    pub pending_dynamic_scripts: Vec<NodeId>,
    pub pending_dynamic_images: Vec<NodeId>,
    pub current_script: Option<NodeId>,
    pub history_state: String,
    pub(crate) has_base_element: bool,
    pub(crate) html_bytes: usize,
    pub(crate) owner_fingerprint: u64,
}
```

- **所有者マップは親ごとに持つ**: `NodeId` は文書ごとの Arena インデックスなので、グローバルな `NodeId -> FrameId` マップは作らない。`FrameTree.root_children_by_node` がルート文書の owner を子へ写し、各 `FrameDocument.children` が自文書内の owner を子へ写す。これにより `(親 FrameId, owner NodeId)` が一意になる。
- `FrameFailure` は `Network / Blocked / Csp / XFrameOptions / TooLarge / NodeCap / BoxCap / DepthCap / CountCap / Timeout / Unsupported` を持つ。
- `PageEngine` は共有サービスを所有し、子の処理には `FrameServices`（`&NetClient`, `&mut Rasterizer`, `&EngineConfig`, `&mut FrameBudget`, `&mut u32` blocked count など）を渡す。`FrameDocument` はサービスへの参照を保持しないため、`FrameTree` と `Rasterizer` を同時に可変借用できる。
- ルートの `rebuild_layout` / `rebuild_display_list` の後、`FrameTree::sync_with_dom` がルート DOM の `iframe` / `frame` を文書順に走査して `root_children_by_node` と各 `FrameDocument.children` を更新し、スロットを作成・再利用し、削除された owner のフレームを破棄する。子文書内のフレームも同じ処理を再帰的に行う（深さ上限 8）。

#### 2.2 パーサ変更（`browser-html`）

- `ParseOptions`（`crates/browser-html/src/lib.rs:32`）に `frames_enabled: bool`（既定 `true`）を追加する。`max_nodes` / `max_depth` は子フレームの予算に合わせて呼び出し側が設定する。
- `InsertionMode`（`treebuilder.rs:15`）に `InFrameset` / `AfterFrameset` / `AfterAfterFrameset` を追加し、`process_token` のディスパッチと `reset_insertion_mode`（:2914）へ組み込む。
  - `AfterHead` の `<frameset>`（:1557）は head を閉じて `<frameset>` を挿入し、`InFrameset` へ遷移する（現行の `InBody` 遷移を修正）。
  - `InFrameset`: 空白文字は挿入、コメントは現ノードへ、`<html>` は `in_body_rules`、`<frameset>` は入れ子の frameset を挿入、`<frame>` は `insert_void_element("frame", attrs)`（:564）で void 挿入し `discover_frame(attrs)` を呼ぶ、`<noframes>` は `mode_in_head` の raw text 処理へ委譲。`</frameset>` は現ノードが `html` なら無視、そうでなければ pop し、スタック先頭が frameset でなくなったら `AfterFrameset` へ遷移。その他は無視。
  - `AfterFrameset`: 空白・コメント・`<html>`・`<noframes>` を処理し、`</html>` で `AfterAfterFrameset` へ。`AfterAfterFrameset`: コメント・空白・`<html>`・`<noframes>` を処理し EOF まで維持。
  - `InBody` の `<frameset>`（:1752 で無視している箇所）は、`frameset_ok` が真で template 外なら `body` を DOM から外して open stack を `html` まで戻し、frameset を挿入して `InFrameset` へ遷移する。`<frame>` は `InBody` では無視する（通常要素として挿入しない）。
  - `noframes` は `mode_in_head`（:1399）で raw text とし、`frameset_ok = false` を立てる。`frames_enabled=false` のときは `noframes` を通常要素として子をパースし、`frameset` / `frame` は無視する。
- **リソース発見**: `discover_frame` を追加し、`<frame src>` を `ResourceType::Frame` として記録する。`discover_iframe`（:1205）は `srcdoc` 属性がなければ `<iframe src>` を `ResourceType::Frame` として記録する。`src` が空、または `srcdoc` がある場合はネットワーク発見しない。
- **iframe の raw text フォールバック**: 既存の `iframe` 処理（:1948）は `RawKind::RawText` で `</iframe>` までを子テキストとして保持している。これを維持し、レイアウトでは置換リーフとして子ボックスを生成しない。`srcdoc` は属性値として保持し、エンジンが子文書としてパースする。
- `ResourceType`（`browser-common/src/security.rs:29`）に `Frame` を追加する。`browser-blocker/src/options.rs` では `ResourceType::Frame => TYPE_DOCUMENT` に写像し、既存の `$document` / `$subdocument` ルールをそのまま適用する（インデックス形式は不変）。

#### 2.3 DOM / CSS / レイアウト

- **UA CSS**（`crates/browser-css/assets/ua.css`）に追加:
  ```css
  frameset { display: block; }
  frame { display: block; }
  noframes { display: none; }
  iframe { display: inline-block; border: 2px inset #767676; overflow: hidden; }
  ```
  既存の `img, svg, video, canvas, iframe, embed, object { overflow: hidden; }`（:68）と `iframe { border... }`（:69）は上記に統合する。
- **presentational hint**: `browser-css/src/properties.rs::presentational_hints`（:3762）に `body` の `background` 属性を追加し、`background-image: url("...")` の宣言へ写像する（相対 URL は文書の `base_url` で解決される。`PageImageResolver::background_image` が `base_url` をフォールバックに使う）。`html` に背景がなく `body` に背景がある場合はビューポート全面へ伝播させる（`top.htm` の古典的な背景画像のため）。`bgcolor` の既存処理（:3811）は維持する。
- **置換要素**: `browser-layout/src/util.rs` に `is_frame_tag(tag) = iframe | frame` を追加し、`LayoutBox` / `LayoutState::is_leaf`（`state.rs:183`）で `iframe` / `frame` をリーフにする。`leaf_content_size` は `iframe` に既定 `(300.0, 150.0)` を返し、`frame` は frameset がセル矩形を与える。`width` / `height` 属性は既存の `sized_tags`（`properties.rs:3782`）で CSS に反映される。子ボックスは生成しない。
- **frameset レイアウト**: 新規 `crates/browser-layout/src/frameset.rs`（`state.rs` から呼ぶ）を追加する。
  - ルート frameset はビューポート全体（`LayoutContext` の未ズーム CSS px の viewport）を border box とし、入れ子 frameset は割り当てセルを埋める。
  - `rows` / `cols` はそれぞれ垂直方向・水平方向のトラック列を定義し、両方あれば 2D グリッドを構成する（`rows` だけなら 1 列、`cols` だけなら 1 行、どちらも無ければ 1 行 1 列の 100% トラック）。トークンはカンマ区切りで、裸の数値と `Npx`（絶対長）、`N%`（利用可能長に対する割合）、`*` / `N*`（重み N、既定 1）を解釈する。空・不正トークンは `*` 重み 1、負値は 0 として扱う。1 属性あたり最大 256 トラック、frameset ネストは深さ 32 まで（`MAX_TRACKS` / `MAX_FRAMESET_DEPTH`）。
  - 直接の子（`frame` / `frameset`）は行優先（row-major）でセルへ順に割り当てる: 行 0 の列 0..ncols、次に次の行。セル数を超える子は無視し、余ったセルは空のままにする。入れ子 `frameset` は 1 セルを占め、そのセル内で再帰的に分割する。
  - トラック解決は Blink の `FrameSetLayoutAlgorithm::LayoutAxis` に合わせる: fixed（絶対長）を最優先で確保し（不足時は比例縮小）、percent を次に確保（不足時は比例縮小）、star が残りを重み比で消費する。その後余剰があれば percent トラックへ比例配分し、percent が無ければ fixed トラックへ比例配分する。このため `cols="18,82"` のような全裸数値リストは 18% / 82% に伸長し、`cols="100, 50%, *"` のような混在リストでは 100 を固定 100px のまま保つ。`border` 属性（既定 1px、`frameborder="0"` で 0）と `framespacing`（最大 64px）を列間・行間の分離線として確保し、各セルの border box から差し引く。`frame` の `frameborder="0"` は追加枠を 0 にする。
  - 各 `frame` の content box（セル矩形から frame の border/padding を除いたもの）が子ビューポートになる。スクロールバー用のガターは確保せず、フレーム内スクロールバーも描画しない（ホイール / キーでスクロールし、内容はクリップする）。
- **子ビューポート**: 子の `LayoutContext` は `viewport = content_rect.size()`、`zoom = 1.0`、`MediaContext { viewport_width: content_rect.width, viewport_height: content_rect.height, .. }` とする。親の全体ズームは親 display list の `PushTransform(scale(zoom))` が子にも掛かるため、子側で再度 zoom を適用しない（子の `vw`/`vh` はフレーム内容サイズ基準）。親のレイアウトで frame content rect のサイズが変わった場合、子を再スタイル（メディアクエリ）・再レイアウトする。サイズ変化が 0.5px 未満なら再レイアウトを省略してループを防ぐ。
- **display list 合成**:
  - `browser-layout/src/paint.rs::paint_own`（:247）は `iframe` / `frame` の装飾（背景・枠）を描いた後、`DisplayItem::DrawFrame { node: NodeId, content_rect: Rect }` を出力する。これは親の transform / opacity / clip の内側に置かれ、`browser-layout` は子の display list を知らないまま純粋に保たれる。
  - `browser-gfx/src/display_list.rs` の `DisplayItem`（:212）に `DrawFrame` と `PushViewport { viewport: Size, scroll: Point }` / `PopViewport` を追加する。`PushViewport` は子ビューポートのローカル座標系を確立し、ラスタライザは `translate(-scroll)` を適用して子の通常フローをスクロールさせ、内側の `PushFixed` は子スクロールだけを打ち消し、`PushSticky` は子ビューポートと子スクロールでオフセットを計算する（ルートでは従来どおり `effective_scroll` を使う）。`RenderPass::StaticOnly` は子の fixed/sticky もスキップし、`build_overlay_display_list`（`page.rs:2264`）と `overlay_content_bounds` は `PushViewport` を保存コンテキストとして扱う。ラスタライザの `PushFixed` / `PushSticky` / `PushViewport` はビューポートスタックで管理する。
  - エンジンの `expand_frames_in_display_list` が親の `DrawFrame` を再帰的に次の形へ展開する（深さ上限 8）:
    ```text
    PushClip { rect: content_rect }
    PushViewport { viewport: content_rect.size(), scroll: child.scroll }
    PushTransform { matrix: translate(content_rect.x, content_rect.y) }
    ... child.display_list.items（子の PushViewport を含む）...
    PopTransform
    PopViewport
    PopClip
    ```
    未ロード・lazy 待機・失敗フレームは、同じ clip の下に有界の placeholder（`FillRect` + `DrawText`）を出力する。展開後の項目数が上限を超えた場合は残りのフレームを placeholder に落とす。
  - **親タイルキャッシュ所有**: `ScrollTileCache` は `PageEngine` に 1 つだけ。子のスクロール・再レイアウト・可視性変化は `invalidate_frame_composition()` で親 display list を無効化し、overlay display list / overlay layer とタイルキャッシュを全体リセットする（実装は子矩形の部分無効化を行わない）。子自身の `RenderedFrame` やタイルキャッシュは持たない。

#### 2.4 エンジン / ロード

- **共有サービス**: `PageEngine` の `net: NetClient`（`Clone`）、`storage: Option<Arc<Mutex<Storage>>>`、`rasterizer: Rasterizer`、`cfg: EngineConfig`、`cancellation: CancellationToken` と `FrameTree.budget: FrameBudget` を子フレームのロード・スタイル・レイアウト・画像取得で共有する（`FrameTree` の分割借用で `FrameServices` に渡す）。`Rasterizer` の画像キャッシュ・グリフキャッシュ・`TextEngine` はタブで 1 つ、`next_image_id` もタブで 1 つ。Web フォントは既存の `loaded_web_fonts` / `web_font_bytes`（8 MiB 予算）をタブ共有とし、子文書の `@font-face` も同じ予算へ加算する。
- **ロード手順**:
  1. ルート文書のパース・初期スタイル・レイアウト後、`FrameTree::sync_with_dom` でフレームスロットを作る。frameset の `frame` は全件 eager、`iframe` は `loading="lazy"` でなければ eager、`loading="lazy"` は `load = LazyDeferred`・`lazy = Lazy { near_viewport: false }` とする。
  2. 各 eager フレームについて、親の `CspPolicy::allows(ResourceType::Frame, &child_url, &parent_url)` を確認する（`frame-src` → `child-src` → `default-src` の順）。`web_to_local_blocked(parent_url, child_url)` が真なら拒否する（`about:blank` / `about:srcdoc` はローカル生成で許可）。
  3. `src` が無い / `about:blank` は空文書を同期的に生成する（親の origin / base URL を継承）。`srcdoc` は属性値（HTML）を 1 MiB 上限確認後にローカル文書としてパースする（`url = about:srcdoc`、`base_url` は親の base URL、origin は親を継承、CSP は親を継承）。
  4. ネットワーク取得は `FetchRequest::frame(url)` を追加し、`resource_type = ResourceType::Frame`、`source_url = Some(parent_document_url)`、`referrer = Some(parent_url)`（`referrerpolicy` があれば `no-referrer` / `origin` / `same-origin` / `strict-origin-when-cross-origin` の範囲で調整）、`use_credentials = true`、`cors = None`、`cancellation = 共有トークン` を設定して `net.fetch_blocking` を呼ぶ。Cookie ジャー・サードパーティ Cookie ブロック・HTTPS-First・HTTP キャッシュ・ブロッカー・リダイレクトは既存経路をそのまま使う。取得は **タブワーカースレッド上でフレーム順に逐次**行い、フレームごとのスレッドは立てない。タブ全体の eager フレームロードに締切（既定 8 秒、`DEFAULT_FRAME_LOAD_DEADLINE_MS`）を設け、超過分は `Failed(Timeout)` の placeholder にする。`Stop` は共有キャンセルトークンで進行中の子取得も中断する。`referrerpolicy=no-referrer` で `referrer` が `None` になる場合は `source_url` も設定しない（サードパーティ Cookie ブロック / ブロッカーの source 分類は対象 URL にフォールバックする）。
  5. レスポンス本文が `min(cfg.max_html_bytes, DEFAULT_FRAME_MAX_HTML_BYTES)` を超えたら `Failed(TooLarge)`。`Content-Disposition: attachment` はフレームでは表示せず `Failed(Unsupported)` とする。子の応答ヘッダの `Content-Security-Policy` から `frame-ancestors` を評価し、祖先チェーン（ルートを含む全 ancestor URL）のいずれかが不許可なら `Failed(Csp)`。`X-Frame-Options`（`DENY` / `SAMEORIGIN`）も同様に評価し、不許可なら `Failed(XFrameOptions)`。
  6. エンコーディングは既存の `decode_html_bytes(&response.body, response.charset.as_deref())`（Shift_JIS の `<meta charset>` スニッフィング含む）を再利用する。`ParseOptions { scripting_enabled: js_enabled, max_nodes: frame_node_budget, max_depth: MAX_DEPTH, frames_enabled: true }` でパースする（`js_enabled` は Phase 3 のサイト JS 許可・`ALLOW_SCRIPTS`・予算・`JS_ENGINE_AVAILABLE` で決まる）。`base_url` / `<base href>` / `title` / `security` / CSP を子文書へ設定する。
  7. 子文書のスタイルシート・`@font-face`・画像・背景画像を既存のロード処理を `FrameServices` 対応に一般化したヘルパーで取得する（子 favicon は取得・使用しない）。CSP は子文書の `CspPolicy`、ブロッカーは `source_url = 子文書 URL`、cosmetic CSS は子ホスト単位で取得して子の `blocker_css` に保持し、`compute_styles` へ適用する。ブロック件数はタブの `blocked_count` に合算する。
  8. `compute_styles` → `LayoutTree::layout`（子 viewport, zoom=1.0）→ `build_display_list` → 入れ子フレームのロード（深さ・件数上限内）→ 親の `expand_frames_in_display_list` → 親の overlay list 再構築 → 親の `paint_frame`。トップレベルの `LoadFinished` は eager 子フレームのロード完了（成功・失敗・キャップ）後に 1 回だけ送出し、`FrameReady` は合成後の親フレームを 1 回送出する。新しい IPC は不要。
- **lazy / 可視性 / trim**:
  - `loading="lazy"` の `iframe` は初期ロードせず、レイアウト後に frame content rect をビューポート＋上下左右 300 CSS px のマージンで交差判定し、交差したら `check_lazy_frames`（tick / scroll 後）でロードする。`frame` は frameset 内で可視なので eager。
  - タブ非表示（`SetVisibility(false)`）: 共有 `Rasterizer` の trim と親タイル破棄に加え、子の `display_list` を破棄する（`display_list_valid = false`、DOM/style/layout は保持し、再表示時に再構築）。
  - `TrimMemory(Warm)`: 共有キャッシュ trim と子の `display_list` 破棄（`display_list_valid = false`、DOM/style/layout/sheets は保持）。`TrimMemory(Cold)`: 加えて子の `sheets` / `style_index` / `container_sizes` を破棄し、再表示時に子を再スタイル・再 display list 構築する（DOM/style/layout は保持。ルートの Cold trim と同様）。サスペンド（`SuspendTab`）はスナップショット後に `FrameTree` 全体を drop する。
  - オフスクリーンの子フレームが 10 秒以上ビューポート外なら `display_list` を破棄する（`last_visible` で判定、`display_list_valid = false`）。再び交差したら子 display list を再構築して親を再合成する。

#### 2.5 インタラクション

- **ヒットテスト**: `PageEngine::hit_element`（`interact.rs:474`）を `hit_target(x, y) -> Option<HitTarget>` に一般化する。`HitTarget` は `Node(FrameId, NodeId)` または `Frame(FrameId, NodeId)`（フレーム要素自体）。`browser-layout::inspect::hit_test`（:62）はルートの逆ペイント順判定を行うが、フレーム要素に当たった場合は、`LayoutTree::frame_local_point(node, viewport_point, scroll)` で親の transform / clip / sticky / fixed を逆変換したフレーム content box ローカル座標（子ビューポート原点基準、未ズーム CSS px）を返す。その座標を子の `layout.hit_test(local, child.scroll)`（子 zoom=1.0）へ渡し、子がさらにフレーム要素なら再帰的に `HitTarget` を解決する（深さ上限 8）。`pointer-events: none` のフレーム要素は子へルーティングしない。子にヒットがなければフレーム要素自体を返す。
- **ポインタ / フォーカス / 選択 / 検索**: `PointerMove` / `PointerDown` / `PointerUp` は対象フレームの座標へ変換して子の処理へ渡す。子は自文書の `hover_chain` を更新してリンクホバー URL・カーソルを算出し、タブの最後の送出値（`PageEngine.hover_url` / `cursor`）と比較して `HoverUrlChanged` / `CursorChanged` を送出する。子の hover 変更は子の `pending_hover_generation` に記録して tick へ合流させ、子の再スタイル・再 display list 構築後に親を再合成する。クリックで子へフォーカスを移し（`PageEngine.focused_frame: Option<FrameId>` と子の `focused`）、親の選択を解除して子の `selection: Option<TextSelection>` をアクティブにする。`Ctrl/Cmd+A`・`Ctrl/Cmd+C` はアクティブフレーム対象。`FindInPage` はルート→子フレームの文書順に `layout.find_matches` を集計し、`FindMatch` に `frame: Option<FrameId>` を持たせてヒット位置の子フレームと親フレームを双方スクロールして可視化する。`Tab` / `Shift+Tab` のフレーム間フォーカス移動は Phase 2 で、フレーム要素→子の順序で扱う。キー入力は `focused_frame` へルーティングし、PageUp/PageDown/End 等はフォーカス中フレームをスクロールする。
- **ホイール / スクロールチェイン**: `UiToEngine::Scroll` は座標を持たないため、`PageEngine` が最後の `PointerMove` / `PointerDown` の `HitTarget` を保持し、ポインタが子フレーム上なら子を先にスクロールする。子のスクロール可能量を使い切った残分は親フレームへチェインする。子のスクロールは `FrameDocument.scroll` を clamp し、親 display list の generation 更新・親タイルキャッシュと overlay layer のリセット・親の再描画を行う（`paint_frame` または無効化後の `paint_scroll_frame`）。ポインタ情報がない場合はルートをスクロールする。
- **target ナビゲーション**: `link_for_node`（`interact.rs:610`）とフォーム送信（:1341）に `target` 解決を追加する。対象は現在のフレーム文脈で以下へ解決する:
  - 空 / `_self`: 現在のフレーム（ルートならタブ、子ならその子文書を置換）。
  - `_parent`: 親フレーム（ルートなら自分自身）。
  - `_top`: ルート文書（タブのトップレベルナビゲーション）。
  - `_blank`: 既存の `EngineToUi::OpenNewTab`（新規タブ。Ctrl/Cmd/中クリックは background）。
  - 名前付き: `FrameTree` 内の `name` 完全一致を探索し、見つかればそのフレームを遷移させる。見つからない名前は `_blank` と同様に新規タブを開く（新規ウィンドウは作らない）。
  - `sandbox` 付きフレームから `_top` / `_parent` への遷移は `ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION` とユーザー操作がある場合のみ許可する。`allow-forms` がなければフォーム送信を拒否する。
  - 子フレームの遷移は同じ `FrameId` / `owner_node` を維持したまま `FrameDocument` を差し替え、参照元は遷移元フレームの URL とする。子の遷移ではトップレベル履歴を push しない（下記の近似）。
- **履歴 / スナップショット**: `SessionHistoryEntry`（`session.rs:10`）に `frames: Vec<FrameHistoryEntry>` を `#[serde(default)]` で追加し、`FrameHistoryEntry { name, index_path: Vec<u16>, url, scroll_x, scroll_y }` を保持する。トップレベル履歴は従来どおり `history: Vec<SessionHistoryEntry>`。子フレームの遷移は現在の履歴エントリの `frames` マップを更新する（完全な joint session history の近似。子遷移ごとにトップレベル Back/Forward を増やさない）。トップレベル Back/Forward はエントリの URL を再ロードした後、`frames` マップに従って子フレームを記録 URL へ遷移・スクロール復元する。`TabSnapshot`（`session.rs:91`）にも `frames: Vec<FrameHistoryEntry>` を追加し、サスペンド/復元・セッション永続化で同じマップを保存する（最大 16 件、URL は 2 KiB で切詰め、子 DOM や子フォーム入力は保存しない。パスワードは既存方針どおり保存しない）。スナップショットの `estimated_bytes` にフレームマップ分を含め、**200 KB/tab 未満**を維持する。復元時はルートロード後に `(index_path, name)` で一致するスロットへ記録 URL を適用する。

#### 2.6 JavaScript ポリシー

- **Phase 1〜2（静的フレーム、`b904859`）**: 子フレームの `ParseOptions.scripting_enabled` は `false`。子の `<script>` は実行せず、外部スクリプトも取得しない。`<noscript>` は通常 HTML としてパース・表示する。親（ルート）の JS は既存どおり動作する。abehiroshi のような古典的フレームサイトを JS リアルム・クロスフレーム API なしで表示できる。
- **Phase 3（有界な子 JS リアルム、`59f2e7b`）**: 子フレームごとに独立した QuickJS リアルムを、サイト JS 許可時（`javascript.mode` / サイト設定）かつ `sandbox` が `ALLOW_SCRIPTS` を許す場合に限って生成する。`srcdoc` / `about:blank` は親の origin を継承し、ネットワークフレームは URL の origin（sandbox で `ALLOW_SAME_ORIGIN` なしなら opaque）を使う。クロスオリジンでも隔離リアルム（親 DOM アクセスなし）として実行する。サイト JS 無効・`allow-scripts` なし・予算超過（5 個目以降）の子は静的表示のまま。
  - **上限**: 子 1 フレームの QuickJS ヒープは既定 **4 MiB**（`javascript.frame_max_heap_mb`、`Config::validate` で 4〜8 MiB に clamp）。JS 有効フレームは最大 **4**（`max_frame_js_frames`、プール / ヒープ比でも制限）。タブ全体の JS 予算は `JavascriptConfig.max_heap_mb` 既定 **256 MiB** とし、子 JS プールは `frame_js_pool_bytes`（既定 **16 MiB**、`min(16 MiB, total/2)`）。子リアルムが 1 つ以上アクティブな間はルートのヒープ上限を `total - pool`（既定 240 MiB）へ下げ、0 個に戻ると `total` へ復元する（固定 16/16 分割ではなく動的調整）。予算不足の子は JS 無効で静的表示する。
  - **ウォッチドッグ**: 実行予算は既存の基本 2000 ms + ソース比例（512 B あたり 1 ms、上限 8 秒）。子フレームは自文書のタイムアウト回数を持ち、3 回タイムアウトまたは OOM でその子リアルムのみ無効化し、ルート JS と他フレームは継続する。1 tick あたりの子 JS 実行は 16 ms で打ち切る。QuickJS のウォッチドッグは 1 ms を超える OS スケジューリングの停止（プリエンプション）を実行時間から差し引く（`WATCHDOG_PREEMPTION_GRACE = 1 ms`）。ホストブリッジ呼び出し（fetch / モジュール取得等）の時間も差し引く。
  - **スクリプトパイプライン**: 子でもクラシック / 外部 / `defer` / `type=module` / import map（exact/prefix + scopes）、動的 `<script>` / `<img>`、`fetch` / XHR / Promise マイクロタスク、タイマー、Observer、Canvas 2D を既存の `bootstrap.js` とネイティブブリッジで処理する。CSP（インライン / 外部スクリプト）とブロッカーを適用する。
  - **クロスフレーム API**: 同一オリジンに限り `iframe.contentWindow` / `contentDocument`、`frame.contentWindow` / `contentDocument`、`window.parent` / `top` / `frames` / `length` / `frameElement`、子 `location` / タイトル変更 / 履歴更新を提供する。同一オリジンのリモート DOM は `bootstrap.js` のプロキシ（`remoteNode` / `makeRemoteDocument` / `makeRemoteElement`）経由で、文書クエリ（`getElementById` / `querySelector` / `querySelectorAll` / `getElementsBy*`）、`body` / `documentElement` / `head` / `title` / `textContent` / `innerHTML` / 属性 / 生成（`createElement` / `createTextNode` / `createComment` / `createDocumentFragment`）/ 挿入・削除 / `children` / `parentNode` / `style` / `classList` / `dataset` / `getBoundingClientRect` 等の必要サーフェスをカバーする。クロスオリジンでは `contentDocument === null`、`contentWindow.document` / `location.href` / 子からの `parent.document` は `SecurityError`。`postMessage(message, targetOrigin)` / `message` イベントは `targetOrigin` を検証し、`source` に WindowProxy を設定する。`sandbox` の `ALLOW_SAME_ORIGIN` がなければ opaque origin とし、親 DOM アクセス・同一オリジンストレージ・`document.cookie` を拒否する。
  - **実装抽象**: `js_host.rs` の `JsHost` / `HostWorld` が `&mut FrameDocument` とタブ共有サービス（`NetClient` / `Rasterizer` / 設定 / ナビゲーションキュー）を分割借用し、`quickjs.rs` の `frameOp` ネイティブ関数と `bootstrap.js` の `frameCall` が `frame_op` ブリッジ（`frameChildren` / `frameParent` / `frameUrl` / `frameNavigate` / `frameForOwner` / `postMessage` 等）を呼ぶ。子のスクリプト実行は初回ロード完了後に遅延生成し、リアルム生成に失敗した場合は静的表示へフォールバックする。
  - **制限**: リモート DOM プロキシは必要サーフェスのみで、任意のクロスリアルムグローバル変数共有、クロスリアルムのイベントリスナー登録、リアルム間で共有される `sessionStorage` は未実装（リモートプロキシの `addEventListener` は no-op）。子フレーム内 `<select>` のドロップダウンオーバーレイは描画しない。子 JS からの `window.open` は既存 `OpenNewTab` に写像する。

#### 2.7 セキュリティ

- **CSP**: `browser-net/src/csp.rs` の `CspPolicy`（:50）に `frame_src` / `child_src` を追加し、`parse_header` で `frame-src` / `child-src` を解析する。`allows(ResourceType::Frame, url, source_url)` は `frame-src` → `child-src` → `default-src` の順で評価する。親文書の CSP は子取得前に、子文書の CSP は子のサブリソースと `frame-ancestors` に適用する。`srcdoc` は親 CSP を継承する。`frame-ancestors` は既存 `allows_frame_ancestor`（:149）を祖先チェーン全員に対して評価する。
- **X-Frame-Options**: `browser-net/src/xfo.rs` の `XFrameOptions` / `x_frame_options_allows` が `DENY`（全埋め込み拒否）と `SAMEORIGIN`（全祖先が同一オリジンのみ許可）を実装する。未知値・`ALLOW-FROM` は無視する（拒否しない）。CSP `frame-ancestors` と XFO の両方を祖先チェーン全体に対して強制し、どちらかが拒否すれば `Failed(Csp)` / `Failed(XFrameOptions)` の placeholder を表示する。トップレベルナビゲーションには適用しない。
- **sandbox**: `SandboxFlags` を `browser-common/src/security.rs` に bitflags で追加し、`iframe` の `sandbox` 属性をパースする（`Option<SandboxFlags>`、`None` は無制限、空属性は全制限）。対象は最小 4 フラグ: `ALLOW_SCRIPTS`、`ALLOW_SAME_ORIGIN`、`ALLOW_FORMS`、`ALLOW_TOP_NAVIGATION_BY_USER_ACTIVATION`。未知のトークンは無視する。`allow-scripts` と `allow-same-origin` の併用は仕様どおり警告なしで許可するが、サンドボックスを実質無効化し得る点をドキュメントに明記する。`ALLOW_SAME_ORIGIN` がなければ `FrameOrigin::Opaque` とする。
- **同一オリジン / クロスオリジン隔離**: `FrameOrigin` は `origin_of(url)` の tuple origin、`about:blank` / `about:srcdoc` は親の origin 継承、`data:` は opaque、`sandbox` で `ALLOW_SAME_ORIGIN` なしは opaque とする。`FrameDocument` の origin は Phase 3 の `contentWindow` / `parent` / `postMessage` のアクセス制御に使われ、クロスオリジンフレームの DOM は一切公開しない。opaque origin のフレームは Cookie / localStorage を拒否し、同一オリジンストレージにもアクセスできない。将来のプロセス分離（docs/07 §4.4）でもこの境界を維持できるよう、フレーム間のデータ受け渡しは `FrameId` とシリアライズ可能な値に限定する。
- **ネットワーク / Cookie / CORS / Referrer / ブロッカー**: フレーム文書取得は `ResourceType::Frame`、`source_url = 親文書 URL`、`referrer = 親 URL` で共有 `NetClient` を通す。サブリソースは `source_url = 子文書 URL`、`referrer = 子 URL`。Cookie は `NetClient` の単一 `CookieJar` を共有し、サードパーティ Cookie ブロックは `source_url` と対象ホストで判定される。`referrerpolicy=no-referrer` は `referrer` と `source_url` の両方を抑制するため、サードパーティ Cookie ブロック / ブロッカーの source 分類は対象 URL にフォールバックする。Phase 3 の子 `fetch` / XHR / モジュールは既存の `browser-net` CORS（`CorsRequest` / `CorsMode` / `CredentialsMode`）を子文書の origin で通す。CORS レスポンスが共有 HTTP キャッシュをバイパスする既存制約は維持する。`web_to_local_blocked` を親→子の取得にも適用し、`http(s)` から `file:` / `about:` へのフレーム取得を拒否する（`about:blank` / `about:srcdoc` のローカル生成は例外）。ブロッカーは `ResourceType::Frame => TYPE_DOCUMENT` で `$subdocument` を適用し、cosmetic CSS は子ホストで共有ブロッカーから取得、ブロック件数はタブ集計する。

### 3. メモリ・性能予算

以下の既定値を実装済み（`EngineConfig` の builder と `Config::validate` で clamp する）:

| 項目 | 既定値 | ハード上限 / 根拠 |
| --- | --- | --- |
| 子フレーム数 / タブ | 16 | 32。超過分は `Failed(CountCap)` placeholder |
| フレームネスト深さ | 8（root=0） | 8。超過分は `Failed(DepthCap)` placeholder |
| 1 フレーム HTML | 8 MiB | `min(max_frame_html_bytes, 8 MiB, max_html_bytes)`（`DEFAULT_MAX_FRAME_HTML_BYTES`）。超過は `TooLarge` placeholder |
| `srcdoc` | 1 MiB | `min(max_frame_srcdoc_bytes, 1 MiB)`（`DEFAULT_MAX_FRAME_SRCDOC_BYTES`）。超過は placeholder |
| 子フレーム合計 HTML | 16 MiB | `min(max_frame_total_html_bytes, 16 MiB)`（`DEFAULT_MAX_FRAME_TOTAL_HTML_BYTES`）。デコード済み HTML 保持分の合算。超過フレームは placeholder |
| DOM ノード | 子 1 フレーム 100k、子合計 250k | `DEFAULT_MAX_FRAME_DOM_NODES` / `DEFAULT_MAX_FRAME_TOTAL_DOM_NODES` で上限（設定は既定値以下に clamp）。ルートは `browser-dom::MAX_NODES = 500_000` / `MAX_DEPTH = 512`。子は `ParseOptions.max_nodes` と `FrameBudget` で残予算を渡す |
| レイアウトボックス | 子 1 フレーム 100k、子合計 250k | `DEFAULT_MAX_FRAME_LAYOUT_BOXES` / `DEFAULT_MAX_FRAME_TOTAL_LAYOUT_BOXES`。ルートは `boxtree::MAX_BOXES = 500_000` / `MAX_DEPTH = 1024`。子は `LayoutTree::layout` 後に `layout.capped()` または `layout.box_count()` が `limits.max_layout_boxes` / `remaining.layout_boxes` を超える場合に `FrameFailure::BoxCap` placeholder へ劣化する（`LayoutTree::layout` に per-call の box 上限引数はなく、エンジン側で検査する） |
| Display list 項目 | 子 1 フレーム 100k、展開後タブ合計 250k | `DEFAULT_MAX_FRAME_DISPLAY_ITEMS` / `DEFAULT_MAX_FRAME_TOTAL_DISPLAY_ITEMS`。超過時は残りフレームを placeholder にし、親 display list は有界 |
| CSS / フォント / 画像 / グリフ | 共有 | 既存の `MAX_STYLESHEET_BYTES = 10 MiB`、`MAX_RULES = 100_000`、`MAX_INPUT_BYTES = 10 MiB`、画像キャッシュ 32 MiB、グリフ 8 MiB、Web フォント 8 MiB をタブ共有（フレームごとに複製しない） |
| タイル / フレームバッファ | 子フレームごと 0 | 親タブの `ScrollTileCache`（256×128、適応 64〜256 MiB）と 1 枚の `RenderedFrame` のみ。`MAX_FRAME_DIMENSION = 16_384` / `MAX_FRAME_PIXELS = 64 Mi` は親描画にのみ適用 |
| JS（Phase 3） | 子 1 フレーム 4 MiB（`javascript.frame_max_heap_mb` 4〜8 MiB）、最大 4 フレーム | タブ全体 256 MiB（`JavascriptConfig.max_heap_mb` 既定 256）。子 JS プール `min(frame_js_pool_bytes=16 MiB, total/2)`。子リアルムがアクティブな間はルート上限を `total - pool`（240 MiB）に下げ、0 個で `total` に復元。ウォッチドッグは基本 2000 ms + 1 ms/512B（上限 8 秒）、1 tick 16 ms、3 回タイムアウト/OOM で子リアルムのみ無効化。ヒープ 85% 到達時は GC 後に JS を停止。1 ms 超の OS スケジューリング停止は実行時間から差し引く |
| スナップショット | < 200 KB/tab | フレーム URL マップ最大 16 件、URL 2 KiB 上限。子 DOM・子フォームドラフトなし（パスワードは既存方針で保存禁止） |
| ロード締切 | eager 子フレーム合計 8 秒 | 既存 `DEFAULT_REQUEST_TIMEOUT_MS = 30_000` は 1 リクエストに適用。締切超過分は `Failed(Timeout)` placeholder |
| オフスクリーン / 非表示 | 10 秒 / 即時 | オフスクリーン 10 秒で子 `display_list` 破棄。非表示タブは子 display list を即時破棄。Warm/Cold trim は §2.4 |

**メモリ集計**: `FrameDocument::estimated_bytes()` / `overhead_bytes()` を実装し、`PageEngine::memory_stats()` でルートと子を合算する。子の DOM / style / layout / display list / JS は `TabMemoryStats` の既存フィールドへ加算し、`frame_count: u32` と `frame_overhead_bytes: usize`（フレーム構造体・URL・stylesheet キャッシュ等、DOM 等と重複しない分）を `#[serde(default)]` で追加した。`about:memory` の `memory_body` に "Frames" と "Frame metadata" 行を表示する。`Rasterizer` のキャッシュはタブで 1 回だけ計上し、フレームごとに重複計上しない。

**RSS 影響（QA 実測と未実測の見積もり）**:
- abehiroshi（小さい静的フレーム 2 枚）: 追加スレッド・NetClient ランタイム・Rasterizer・タイル・フルフレームバッファは 0。Phase 1〜3 QA の実測では headless の RSS は **約 41〜43 MB**。設計時の追加ヒープ見積もりは **約 0.1〜0.3 MiB**、RSS 増は 1 MiB 未満を目標とし、1 タブ < 80 MB の既存目標内に収まる。
- 5 iframe の Phase 3 QA ケース: 実測 RSS は **約 36〜38 MB**（タブ共有リソースのみでフレームごとのスレッド・タイルキャッシュ・フルフレームバッファなし）。
- 16 iframe ストレス（小さい静的文書、未実測の見積もり）: フレームあたり数十 KiB〜数百 KiB、合計 **32 MiB 未満** の追加ヒープ、RSS も 1 タブ目標内を目標とする。最大予算まで使う悪意ある入力でも DOM 250k・HTML 16 MiB・display list 250k・JS 256 MiB で有界化され、フレーム数×解像度のピクセルバッファは発生しない。

### 4. 実装フェーズと受入基準

#### Phase 1（abehiroshi を表示する最小標準フレーム、実装済み: `b904859`）

- パーサ: `InFrameset` / `AfterFrameset` / `AfterAfterFrameset`、void `frame`、`discover_frame`、`iframe` / `frame` の `ResourceType::Frame`、`noframes` raw text、`srcdoc` 属性保持。`ParseOptions.frames_enabled`。
- CSS / レイアウト: UA CSS（`frameset` / `frame` / `noframes` / `iframe`）、`body[background]` presentational hint とキャンバス伝播、frameset `cols` / `rows`（px / % / `*`、border / frameborder、両方指定時の 2D グリッドと行優先割当、片軸/未指定の 100% 単一トラック）、`iframe` / `frame` 置換リーフと既定 300×150、子ビューポート（zoom=1.0）、`DrawFrame` / `PushViewport` と display list 展開、親タイルキャッシュ所有。
- エンジン: `FrameTree` / `FrameDocument` / `FrameBudget`、共有 `NetClient` / `Storage` / `Rasterizer`、Shift_JIS デコード再利用、子取得・CSP `frame-src` / `child-src` の取得前チェック・子応答の `frame-ancestors` / `X-Frame-Options` チェック・`sandbox` 属性のパースと基本強制（`ALLOW_FORMS` なしの送信拒否、`_top` / `_parent` 遷移制限）、子スタイル / レイアウト / display list、placeholder、target 解決（`_self` / `_parent` / `_top` / `_blank` / named）、ヒットテスト / クリック / ホイールスクロールチェイン / ホバー URL / カーソル、フレーム URL の履歴・スナップショット、`TabMemoryStats` / `about:memory` 集計。
- **受入基準**:
  - パーサ単体テスト: frameset 文書で `<frame>` が void として正しく挿入され、`noframes` が raw text、`iframe` の raw text フォールバックが保たれ、`ResourceType::Frame` が発見される。
  - レイアウト単体テスト: `cols="18,82"` / `rows` / px / % / `*` / `rows`+`cols` の 2D グリッド行優先割当 / 片軸・未指定の 100% 単一トラック / border の矩形、`iframe` 既定 300×150、子 content box と親 zoom の分離。
  - エンジンテスト（ローカル `TestServer`、Shift_JIS の `<meta charset=shift_jis>` + `<frameset cols="18,82"><frame src="menu.htm" name="left"><frame src="top.htm" name="right"></frameset>`）: 左右の内容と背景が描画され、ピクセル検査で 18% / 82% の配置を確認。`Referer` が親 URL、`Accept` が HTML、Cookie / ブロッカー / CSP が共有経路を通ることを確認。
  - インタラクション: 子リンクのクリックで `_self` が子のみ更新、`_parent` / `_top` / `_blank` / named が正しく解決。子フレーム上のホイールが子→親へチェイン。`FindInPage` が子の一致を集計。`TabSnapshot` にフレーム URL マップが入り 200 KB 未満。
  - 上限 / 劣化: 17 個目以降・深さ 9・8 MiB 超 HTML・ノード/ボックス/display list 上限超過・取得失敗・CSP `frame-src` / `child-src` 拒否・`frame-ancestors` / XFO `DENY`・`SAMEORIGIN` 拒否・sandbox 基本強制（フォーム送信・`_top` / `_parent` 遷移）で placeholder が出てクラッシュしない。
  - 回帰: 既存テストが全て通過し、Google / FreeBSD / GitHub / YouTube の静的表示に退行がないこと（ヘッドレス / 手動 QA）。実サイト `https://abehiroshi.la.coocan.jp/` のヘッドレス PNG と GUI で、Shift_JIS のメニュー・本文・背景が表示され、左右フレームのリンク遷移とスクロールが動作することを確認する。

#### Phase 2（iframe 完全性とメモリ制御、実装済み: `b904859`）

- `srcdoc` の完全実装（1 MiB、親 base URL / origin 継承、親 CSP 継承）、`about:blank`、`name`、`loading="lazy"` の可視判定、`sandbox` 全 4 フラグと opaque origin の完全適用、`frame-ancestors` / `X-Frame-Options` の複数祖先・`srcdoc`・併用ケースの完全検証（Phase 1 の基本チェックを拡張）、入れ子 frameset、`iframe` の置換サイジング（`width` / `height` / CSS / 既定 300×150 / border）、オフスクリーン trim、非表示 / Warm / Cold trim、フレーム間の選択・検索・フォーカス・`Tab` 順、子フォームの基本動作、referrer policy サブセット。
- **受入基準**: `srcdoc`（1 MiB 上限、親 base URL / origin / CSP 継承、超過時 placeholder）/ lazy（可視になるまでリクエストされない）/ sandbox（4 フラグ解析、`allow-same-origin` なしで opaque origin、`allow-forms` なしで送信拒否、`_top` のユーザー操作制限。スクリプトは Phase 3 で `allow-scripts` を強制）/ 複数祖先・`srcdoc` の `frame-ancestors` と XFO `DENY`・`SAMEORIGIN` / CORS・Cookie・Referer のローカル HTTP テスト。オフスクリーン / 非表示 / Cold trim 後に `TabMemoryStats` と実メモリが減少し、再表示で正しく再描画されること。入れ子 frameset と iframe の layout / hit test テスト。

#### Phase 3（有界な子 JavaScript、実装済み: `59f2e7b`）

- 実装: `js_host.rs` の `JsHost` / `HostWorld` と `frame_op` ブリッジ、`bootstrap.js` の WindowProxy / リモート DOM プロキシ、子ごとの QuickJS リアルム（既定 4 MiB、`javascript.frame_max_heap_mb` 4〜8 MiB）、最大 4 JS フレーム、子プール 16 MiB、ルート上限の動的調整（タブ合計 256 MiB）。子スクリプトパイプライン（クラシック / 外部 / `defer` / `module` / import map、動的スクリプト、`fetch` / マイクロタスク / タイマー / Observer、CSP / ブロッカー）、同一オリジンの `contentWindow` / `contentDocument` / `frame.contentWindow` / `frame.contentDocument` / `parent` / `top` / `frames` / `length` / `frameElement`、`postMessage` / `message`（`targetOrigin` 検証、`source` WindowProxy）、クロスオリジン隔離（`contentDocument === null`、`document` / `location.href` / `parent.document` の `SecurityError`）、`sandbox` 4 フラグ強制、子ナビゲーション / タイトル / Canvas / 動的ネストフレーム。
- **受入結果**（`--features js-engine`）: `crates/browser-engine/tests/frames_tests.rs` の Phase 3 テストが通過。Phase 3 QA ハーネス（`/tmp/frames_phase3_qa`）は 132 PASS / 0 FAIL（同一オリジン DOM / `postMessage`、クロスオリジン隔離 / `postMessage`、sandbox 各変種、ウォッチドッグ 3 回タイムアウト、5 個目の JS フレーム静的、子ナビゲーション / Canvas、abehiroshi）。子 JS 無効時は Phase 1〜2 と同一の静的描画・`<noscript>` 表示を維持する。

#### テスト戦略と検証コマンド

- **単体 / 結合テスト**: `browser-html`（frameset モード・void frame・noframes・iframe rawtext・srcdoc 発見）、`browser-layout`（`frameset.rs` の 2D グリッド分割・トラック配分・iframe 既定サイズ・子 content rect・body background）、`browser-net`（`ResourceType::Frame` のブロッカー写像、CSP `frame-src` / `child-src`、`XFrameOptions` / `x_frame_options_allows`、CORS / Cookie / Referer、Shift_JIS 応答）、`browser-gfx`（`crates/browser-gfx/tests/viewport.rs` の `DrawFrame` / `PushViewport` / `PushFixed` / overlay パリティ）、`browser-engine`（`crates/browser-engine/tests/frames_tests.rs` 43 テスト、`frames.rs` 単体テスト、`TestServer` による CSP / XFO / CORS / Cookie / 上限 / エラー / ヒット・スクロール・target / 履歴・スナップショット / メモリ集計 / Phase 3 子 JS）。既存の `crates/browser-engine/tests/support/mod.rs` の `TestServer` / `make_engine` を再利用し、外部ネットワークに依存しない。
- **ロバストネス**: 深い入れ子 frameset / iframe、自己参照 `src`、巨大 `cols` リスト、極端な `srcdoc`、上限超過、CSP 拒否、XFO 拒否、不正 Shift_JIS を `frames_tests.rs` / `robustness_tests.rs` で検証しパニック 0 件を確認する。
- **実サイト QA**: abehiroshi のヘッドレス PNG / GUI 操作（左メニュー→右フレーム遷移、スクロール、戻る）、Google / FreeBSD / GitHub / YouTube の静的表示回帰確認。実サイトは手動 QA とし CI ではローカル fixture のみ。
- **コマンド**: `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings`、`cargo test --workspace --all-features`、`cargo test --workspace --no-default-features`、`cargo build --release -p browser-app`、ヘッドレス確認 `cargo run -p browser-app -- --headless-render out.png --window-size 1024x768 <URL>` / `--dump-dom` / `--dump-layout`。メモリは `TabMemoryStats` / `about:memory` と RSS 計測（`scripts/bench.sh` の GUI RSS ヒント）で確認する。
- **検証結果（2026-12-28）**: `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --all-features -- -D warnings`、`cargo test --workspace --all-features`（838 passed）、`cargo test --workspace --no-default-features`（740 passed）、`cargo build --release -p browser-app`（15,947,072 bytes、SHA-256 `f5892940…`）が成功。実サイト `https://abehiroshi.la.coocan.jp/` は左 / 右フレームが 230.22 px / 1048.78 px（17.99% / 81.94%）で Shift_JIS のメニュー / 本文と body 背景を描画し、左メニューの `target="right"` クリックで右フレームのみ更新・トップレベル履歴不変を確認した。Google / FreeBSD / GitHub rust / YouTube のデフォルト描画は Phase 2 ベースラインとバイト一致、パニックなし。

### 5. トレードオフ・偏差・残課題

- **単一スレッド / 単一プロセス**: フレームごとのスレッド・プロセス分離は行わない。子取得はタブワーカー上で逐次実行されるため、遅いフレームはタブのロード完了を遅らせる（全体締切 8 秒と `Stop` キャンセルで有界化）。プロセス分離は将来の v2 課題（docs/07 §4.4）であり、本設計は `FrameId` とシリアライズ境界を維持して移行余地を残す。
- **フレームごとのタイルキャッシュなし**: 子スクロール・再レイアウトは親 display list の再構築と親タイルキャッシュの全体リセット（`invalidate_frame_composition`）を伴う。部分無効化は未実装のまま残す（メモリと実装を優先したトレードオフ）。
- **子 JS の制限**: 同一オリジン優先・最大 4 リアルム・32 MiB 予算の範囲であり、完全な iframe / WindowProxy / クロスオリジン DOM を目指さない。リモート DOM プロキシは必要サーフェスのみで、任意のクロスリアルムグローバル変数共有、クロスリアルムのイベントリスナー登録、リアルム間で共有される `sessionStorage` は未実装。子フレーム内 `<select>` のドロップダウンオーバーレイは描画しない。サイト JS 無効・`allow-scripts` なし・予算超過（5 個目以降）の子は JS なしで静的表示する。
- **joint session history の近似**: 子フレーム遷移はトップレベル履歴を push せず現在エントリのフレーム URL マップを更新する。トップレベル Back/Forward は URL マップを復元するが、子遷移単位の Back/Forward や `history.length` の完全一致は保証しない。将来 joint session history が必要なら `SessionHistoryEntry` の構造を拡張する。
- **sandbox サブセット**: 4 フラグのみ。`allow-popups` / `allow-modals` / `allow-downloads` / `allow-pointer-lock` / `credentialless` / CSP `sandbox` ディレクティブは対象外。`X-Frame-Options: ALLOW-FROM` は無視する。`allow-scripts` + `allow-same-origin` の併用は仕様どおり許可する。
- **クロスオリジン DOM 制限**: クロスオリジンの DOM 参照は不可、`postMessage` と制限付き `location` 書込みのみ。`contentDocument === null`、`contentWindow.document` / `location.href` / 子の `parent.document` は `SecurityError`。`window.open` は既存 `OpenNewTab` に写像し、新しいウィンドウは作らない。
- **表示の近似**: フレーム内スクロールバーは描画しない（ホイール / キー操作、内容クリップ）。frameset の枠線は `border` / `frameborder` / `framespacing` の近似で、`noresize` ドラッグや `scrolling="no"` は無視する。`body[background]` のキャンバス伝播は `html` が透明な場合の近似。`referrerpolicy` はサブセットのみで、`no-referrer` は `source_url` も抑制する。CORS レスポンスが共有 HTTP キャッシュをバイパスする既存制約を引き継ぐ。
- **`noframes`**: フレーム対応 UA のため常に非表示。フレーム機能を無効化する将来設定や全フレーム失敗時に `<noframes>` を再パースする仕様は採用せず、有界 placeholder を優先する（必要なら別 ADR）。
- **ウォッチドッグの近似**: QuickJS ウォッチドッグは 1 ms を超える OS スケジューリング停止をプリエンプションとして実行時間から差し引くため、極端に負荷の高い環境ではタイムアウト検出が実際の CPU 時間より緩やかになる。
- **解決済みの設計論点**: (1) 子 JS 有効時はルート上限を `total - pool` へ動的に下げ、子リアルムが 0 個に戻ると復元する方式で確定（固定 16/16 分割ではない）。(2) 親タイル無効化は全体リセットのまま（部分化は将来課題）。(3) `frame-src` / `srcdoc` は親 CSP 継承 + `ResourceType::Frame` の `allows` 評価で実装。(4) `TabMemoryStats` に `frame_count` / `frame_overhead_bytes` を明示フィールドとして追加。(5) フレーム内フォームドラフトのスナップショットは未実装の残課題。(6) `loading="lazy"` は `iframe` のみに適用し、frameset の `frame` は常に eager。
- **将来の標準追加との整合**: 新しいフレーム関連機能を追加する際は、(a) タブ共有サービス（`NetClient` / `Storage` / `Rasterizer` / タイル / ウォッチドッグ）を複製しない、(b) フレームごとのピクセルバッファやタイルキャッシュを持たない、(c) `FrameBudget` と `TabMemoryStats` に上限・計上を追加する、(d) 未対応 / 上限超過時は placeholder へ劣化する、(e) ローカル fixture と実サイト QA を追加する、を必須のレビュー基準とする。これにより WHATWG / CSP / Fetch の標準改訂へ追従しつつ軽量性を維持する。

### 6. 参照

- **設計ドキュメント**: `docs/01-requirements.md` §3.1（HTML/CSS）、§3.4（JS 段階導入）、§4（非機能目標）、§5（対象サイト）、§6（残存スコープ外） / `docs/02-architecture.md` §2（クレート DAG）、§3（スレッドモデル）、§4（IPC）、§5（メモリ統計） / `docs/03-rendering-engine.md` §1（Arena DOM）、§2（HTML パーサ）、§4（レイアウト）、§5（DisplayList / タイル / 画像） / `docs/05-js-and-interactivity.md` §1（ヒットテスト・イベント）、§3（JS 戦略・Watchdog） / `docs/07-storage-and-security.md` §2（config）、§4.2（DoS 上限）、§4.3（CSP / SOP / Cookie / CORS）、§4.4（将来のマルチプロセス） / `docs/09-roadmap-and-testing.md` §1（M5）、§3（テスト戦略） / [ADR-0001](./0001-full-scratch-rust-engine.md), [ADR-0002](./0002-arena-dom-and-tab-suspend.md), [ADR-0004](./0004-javascript-strategy.md), [ADR-0005](./0005-web-fonts.md), [ADR-0006](./0006-web-platform-dom-shadow-cors.md)
- **共通 / セキュリティ**: `crates/browser-common/src/ids.rs`（`NodeId` / `TabId`）、`security.rs:29`（`ResourceType`）、`session.rs:10`（`SessionHistoryEntry`）、`:91`（`TabSnapshot`）、`:149`（`TabMemoryStats`）、`frame.rs:13`（`RenderedFrame`）、`memory.rs:8`（`MemoryUsage`）、`ipc.rs:207`（`EngineToUi::FrameReady`）、`url.rs:157`（`origin_of`）
- **DOM / HTML / CSS**: `crates/browser-dom/src/lib.rs:27,29`（`MAX_NODES = 500_000`, `MAX_DEPTH = 512`）、`crates/browser-html/src/lib.rs:32`（`ParseOptions`）、`:57`（`DiscoveredResource`）、`treebuilder.rs:15`（`InsertionMode`）、`:564`（`insert_void_element`）、`:1112`（`discover`）、`:1205`（`discover_iframe`）、`:1399`（`noframes` rawtext）、`:1524`（`mode_after_head`）、`:1557`（`frameset`）、`:1713`（`in_body_start_tag`）、`:1948`（`iframe`）、`:2914`（`reset_insertion_mode`）、`decode.rs:14`（`decode_html_bytes`）、`crates/browser-css/assets/ua.css:67-69`、`crates/browser-css/src/properties.rs:3762`（`presentational_hints`）、`:3782`（`sized_tags`）、`:3811`（`bgcolor_tags`）、`crates/browser-css/src/parser.rs:22`（`MAX_RULES = 100_000`）、`tokenizer.rs:8`（`MAX_INPUT_BYTES = 10 MiB`）
- **レイアウト / グラフィックス**: `crates/browser-layout/src/boxtree.rs:19,22`（`MAX_BOXES = 500_000`, `MAX_DEPTH = 1024`）、`:26`（`BoxKind`）、`:91`（`LayoutBox`）、`:205`（`BoxTreeBuilder`）、`:1280`（`effective_element_display`）、`util.rs:250`（`is_image_tag`）、`state.rs:183`（`is_leaf`）、`:197`（`leaf_content_size`）、`lib.rs:64`（`LayoutContext`）、`:242`（`LayoutTree`）、`:261`（`layout`）、`:557`（`build_display_list`）、`:633`（`hit_test`）、`paint.rs:19`（`build_display_list`）、`:247`（`paint_own`）、`inspect.rs:62`（`hit_test`）、`crates/browser-gfx/src/display_list.rs:212`（`DisplayItem`）、`:349`（`DisplayList`）、`raster.rs:45,47`（`MAX_FRAME_DIMENSION = 16_384`, `MAX_FRAME_PIXELS = 64 Mi`）、`:166`（`Rasterizer`）、`:355`（`render`）、`:493`（`render_region_pixels`）、`:519`（`render_static_region_pixels`）、`:546`（`overlay_content_bounds`）
- **ネットワーク / エンジン**: `crates/browser-net/src/request.rs:148`（`FetchRequest`）、`:280`（`ResourceResponse`）、`client.rs:75`（`NetClient`）、`csp.rs:50`（`CspPolicy`）、`:105`（`allows`）、`:149`（`allows_frame_ancestor`）、`config.rs:8-20`（ネットワーク既定上限）、`crates/browser-blocker/src/options.rs:1-29`（`ResourceType` ビット写像）、`crates/browser-engine/src/config.rs:10`（`DEFAULT_MAX_HTML_BYTES = 32 MiB`）、`:14`（`EngineConfig`）、`page.rs:94-108`（スクロールタイル定数 64〜256 MiB）、`:429`（`PageEngine`）、`:928`（`memory_stats`）、`:1615`（`rebuild_display_list`）、`:1644`（`paint_frame`）、`:1681`（`paint_scroll_frame`）、`:2264`（`build_overlay_display_list`）、`load.rs:24-31`（`MAX_STYLESHEET_BYTES`, `MAX_JS_DEPTH`, `MAX_JS_TIMEOUTS_PER_LOAD`）、`:322`（`navigate_internal`）、`:488`（HTML サイズ検査）、`:515`（CSP パース）、`:573`（`decode_html_bytes`）、`:576`（`ParseOptions`）、`interact.rs:25`（`handle_command`）、`:186`（`scroll_by`）、`:304`（`find_in_page`）、`:474`（`hit_element`）、`:610`（`link_for_node`）、`:914`（`perform_click_default`）、`:1341`（`form_submit`）、`:1454`（`key_input`）、`snapshot.rs:14`（`snapshot`）、`:37`（`restore_from_snapshot`）、`:105`（`clear_for_suspend`）、`js_host.rs:266`（`same_origin`）、`worker.rs:56`（`TabWorker::spawn`）、`:420`（`run_worker_loop`）、`crates/browser-js/src/types.rs:9-13`（`DEFAULT_MAX_HEAP_BYTES = 32 MiB`, `DEFAULT_MAX_EXECUTION_MS = 100`）、`quickjs.rs:314-325`（ソース比例ウォッチドッグ）、`crates/browser-storage/src/config.rs:133`（`MemoryConfig`）、`:204`（`JavascriptConfig`）、`crates/browser-net/src/about.rs:224`（`memory_body`）、`crates/browser-app/src/session.rs`（スナップショット永続化）

## 追記（2027-01-01）: JS ヒープ既定の無制限化

- 子フレーム JS の既定ヒープ上限を 4 MiB から **0（無制限）** に変更した（`javascript.frame_max_heap_mb = 0`。正の値は従来どおり 4〜8 MiB に clamp）。ルートの `javascript.max_heap_mb` も既定 **0（無制限）** とし、正の上限を設定した場合のみ 85% ヒープ圧力ガードと子プール（16 MiB、`min(frame_js_pool_bytes, total/2)`）によるルート上限調整を行う。最大 4 子 JS リアルム、3 回タイムアウト/OOM でその子のみ無効化、1 tick 16 ms の制限は維持する。経緯と詳細は `docs/09` §6.15 を参照。
