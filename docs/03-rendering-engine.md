# 03. フルスクラッチ・レンダリングエンジン設計

本ドキュメントでは、本ブラウザの中核となるフルスクラッチ描画パイプライン（HTML5 パース → Arena DOM → CSS3/Style → Layout → Paint/DisplayList → Rasterization）の具体的なデータ構造とアルゴリズムを定義する。

```mermaid
flowchart LR
    Bytes["UTF-8 / Byte Stream"] --> HtmlTok["HTML5 Tokenizer"]
    HtmlTok --> TreeBuild["Tree Builder"]
    TreeBuild --> Dom["Arena DOM (DomTree)"]
    CssBytes["CSS Bytes (UA + Author + Blocker)"] --> CssParse["CSS3 Parser"]
    CssParse --> StyleSheet["Stylesheet Rules"]
    Dom --> StyleRes["Style Resolver (Cascade & Inherit)"]
    StyleSheet --> StyleRes
    StyleRes --> StyleTree["ComputedStyle Table (NodeId -> Arc<ComputedStyle>)"]
    Dom --> LayoutTree["Layout Box Tree"]
    StyleTree --> LayoutTree
    LayoutTree --> LayoutAlgo["Layout Algorithms (BFC/IFC/Flex/Table/Grid)"]
    LayoutAlgo --> FragTree["Fragment / Geometry Tree"]
    FragTree --> Painter["Painter (Stacking Contexts)"]
    Painter --> DisplayList["DisplayList"]
    DisplayList --> Raster["Tile Rasterizer (tiny-skia + cosmic-text)"]
```

---

## 1. Arena ベース DOM（`browser-dom`）

従来のブラウザ実装や簡易実装で `Rc<RefCell<Node>>` を使うと、親子・兄弟間の循環参照によるメモリリーク、参照カウント操作コスト、ヒープ断片化が発生する。
本設計では **単一 `Vec<Node>` によるインデックスベース Arena（`DomTree`）** を採用する（[ADR-0002](./adr/0002-arena-dom-and-tab-suspend.md)）。

### コアデータ構造

```rust
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct NodeId(pub u32); // 0 は Document ルート

/// 文字列の重複保持を防ぐインターンハンドル（タグ名・属性名・頻出クラス名用）
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct Atom(pub u32);

pub struct DomTree {
    pub nodes: Vec<Node>,
    pub free_list: Vec<NodeId>,     // 削除ノードの再利用スロット
    pub atoms: StringInterner,      // タグ/属性名のインターンテーブル
    pub id_index: HashMap<String, NodeId>, // #id 高速検索用インデックス
    pub generation: u64,            // DOM変更検知カウンタ
}

pub struct Node {
    pub parent: Option<NodeId>,
    pub first_child: Option<NodeId>,
    pub last_child: Option<NodeId>,
    pub prev_sibling: Option<NodeId>,
    pub next_sibling: Option<NodeId>,
    pub flags: NodeFlags,           // dirty_style, dirty_layout, is_hovered, is_focused, ...
    pub data: NodeData,
}

pub enum NodeData {
    Document { quirks_mode: QuirksMode },
    Doctype { name: String },
    Element(ElementData),
    Text(String),
    Comment(String),
}

pub struct ElementData {
    pub tag: Atom,
    pub namespace: Namespace,       // Html, Svg, MathMl
    pub id: Option<Atom>,           // キャッシュされた id 属性
    pub classes: SmallVec<[Atom; 4]>, // キャッシュされた class 属性群
    pub attrs: Vec<Attribute>,      // (name: Atom, value: String)
    pub inline_style: Option<Vec<CssDeclaration>>,
    pub form_state: Option<Box<FormControlState>>, // <input>/<textarea>/<select> 状態
}
```

### 省メモリ＆安全性ルール
- **タブサスペンド時**: `DomTree` 構造体をそのまま `drop()` するだけで全ノード・属性・インターン文字列が一括解放される（循環参照ゼロ）。
- **DoS 制限**: 最大ノード数（デフォルト 500,000）、最大ツリー深度（デフォルト 512）を超えた場合はそれ以上のネストを平坦化して防御する。

---

## 2. HTML5 パーサ（`browser-html`）

WHATWG HTML Living Standard の構文解析仕様に準拠した **ストリーミング可能なトークナイザ＋ツリービルダー** をフルスクラッチ実装する。

### 2.1 文字コード処理
- HTTP `Content-Type` ヘッダの `charset`、BOM、先頭 1024 バイト内の `<meta charset="...">` プリスキャンにより文字コードを判定し、`encoding_rs` で UTF-8 へデコードする（Shift_JIS / EUC-JP 等の日本語レガシーサイトも文字化けなく閲覧可能にする）。

### 2.2 トークナイザ（状態機械）
- Data, TagOpen, EndTagOpen, TagName, BeforeAttributeName, AttributeName, AttributeValue(Double/Single/Unquoted), ScriptData, RawText (`<style>`, `<textarea>`, `<title>`), Comment, Doctype の各状態を実装。
- HTML 文字実体参照（Named entities: `&amp;`, `&lt;`, `&nbsp;` 等 + 数値実体 `&#123;`, `&#x1F600;`）をコンパイル時生成テーブル（PHF 等）で高速デコードする。

### 2.3 ツリービルダー（エラー回復含む）
- WHATWG の主要 Insertion Modes（`Initial`, `BeforeHtml`, `BeforeHead`, `InHead`, `AfterHead`, `InBody`, `Text`, `InTable`, `InTableBody`, `InRow`, `InCell`, `AfterBody`）に加え、frameset 用の `InFrameset` / `AfterFrameset` / `AfterAfterFrameset` を実装する（`ParseOptions.frames_enabled`、既定 `true`）。
- **実用上必須のエラー回復**:
  - 閉じタグ省略（`<p>`, `<li>`, `<dt>`, `<dd>`, `<tr>`, `<td>`, `</head>`, `</body>`）の自動クローズ。
  - Void 要素（`meta`, `link`, `img`, `br`, `hr`, `input`, `source`, `area`, `base`, `col`, `embed`, `param`, `track`, `wbr`, `<frame>`）の扱い。`<noframes>` は raw text として保持し UA CSS で常に非表示、`<iframe>` の raw text フォールバックは維持する。
  - 簡易 Adoption Agency Algorithm（`<b><i>text</b></i>` のような交差インラインタグ修復）。
- **外部リソース発見フック**:
  - `<link rel="stylesheet">`, `<img src="...">`, `<link rel="icon">`, `<script src="...">`（JS有効時）をパース中に発見したら、ツリー構築完了を待たずに並列プリフェッチ要求を `browser-net` へ発行する。`<frame src>` と `srcdoc` を持たない `<iframe src>` は `ResourceType::Frame` として発見する（`srcdoc` はローカル文書としてエンジンがパース）。
  - JS 無効時（Stage 0）は `<noscript>` 内部を通常 HTML としてパースし、`<script>` 内部はテキストとして無視する。

---

## 3. CSS3 パーサ・セレクタ・カスケード（`browser-css`）

### 3.1 トークナイザ＆パーサ
- CSS Syntax Module Level 3 準拠のトークナイザ（`Ident`, `Hash`, `String`, `Number`, `Percentage`, `Dimension`, `Function`, `AtKeyword` 等）。
- **サポート対象アットルール**:
  - `@media`（`screen`, `all`, `min-width`/`max-width`, `min-height`/`max-height`, `width`/`height`/`device-width`/`device-height`/`aspect-ratio`/`resolution` の範囲構文 `<`/`<=`/`>`/`>=`（`(width>=768px)` と `(768px<=width)` の両形式、空白任意）、`prefers-color-scheme`, `and`/`or`/`not` のネスト）
  - `@import`（再帰深度上限 8）
  - `@supports`（対応プロパティ判定によるフォールバック）
  - `@font-face`（WOFF1・WOFF2・生 TTF/OTF の Web フォント読み込み。WOFF2 は純 Rust の `wuff 0.2.10` でデコードし、ヘッダの `totalSfntSize` を事前検証。`local()` はインストール済みフォントのファミリ/PostScript 名へエイリアス。文書 CSS と登録済み Web フォントはインライン SVG の resvg には渡さない）
  - `@layer`（カスケードレイヤー）
  - `@property`（登録カスタムプロパティの `initial`/`inherits` を保持）
  - `@container`（コンテナサイズクエリ。`container-type`/`container-name` とコンテナ単位に対応）
- **値・関数**: `min()`/`max()`/`clamp()`/`env()`（安全領域はフォールバックまたは 0）、ネストした `calc()`、モダン単位 `dvh`/`svh`/`lvh`/`dvw`/`svw`/`lvw`/`lh`（行高コンテキスト、未確定時は 16px×1.2 の決定論的近似）、コンテナ単位 `cqw`/`cqi`/`cqh`/`cqb`/`cqmin`/`cqmax`（コンテナ未確定時はビューポート）、`color-mix()`（srgb/srgb-linear）、`inset`、`aspect-ratio`、`text-indent`、`flex-flow`、`grid-template`、数値・負値・span の `grid-area`/`grid-row`/`grid-column`、`box-shadow`（近似ブラー/角丸インセット）、`outline`、`object-fit`（`object-position` 未対応）、`text-overflow: ellipsis` に対応する。
- **エラー回復**: 未知のプロパティ・値・セレクタ・アットルールは仕様通りその宣言またはルールブロック単位でスキップし、後続ルールを壊さない。

### 3.2 CSS 変数（Custom Properties）
- `--var-name` と `var(--var-name, fallback)` は現代の静的サイト・ドキュメントサイト（MDN, GitHub, docs.rs, Tailwind 系）で必須のため、**Milestone 2 から初期対応**する。
- 循環参照検出（解決スタックでチェック）を行い、循環時は `invalid at computed-value time` としてフォールバックする。
- カスタムプロパティは要素ごとに全マップを複製せず、親への参照を持つ持続チェーン（`Arc<CustomProps>`、自身の上書き/トゥームストーンのみ保持）で共有する。`initial`/`inherit`/`unset`、登録プロパティの `initial`/`inherits`、`var()` のフォールバックを維持する。

### 3.3 セレクタマッチング最適化
- **対応セレクタ**: Type (`div`), Universal (`*`), Class (`.foo`), ID (`#bar`), Attribute (`[attr]`, `=`, `~=`, `|=`, `^=`, `$=`, `*=`), Combinators (` `, `>`, `+`, `~`), Pseudo-classes (`:hover`, `:active`, `:focus`, `:visited`, `:link`, `:first-child`, `:last-child`, `:nth-child(An+B)`, `:not()`, `:is()`, `:where()`, `:has()`, `:root`, `:checked`, `:disabled`, `:empty`), Pseudo-elements (`::before`, `::after`).
- **高速化手法**:
  1. **Rule Bucketing**: ルールの最右端セレクタ（Key Selector）に基づき、`id_map` / `class_map` / `tag_map` / `attr_map` / `root_map` / `universal` バケットへ事前分類し、`:is()`/`:where()` の内側キーも利用する。同一要素で複数バケットから得た候補は ID で重複排除し、メディアクエリの有効性はパスごとに事前計算する。
  2. **右から左（Right-to-Left）マッチング**: ほとんどのミスマッチを最右端で即座に棄却する。`:has()` はパス単位の予算と結果キャッシュで有界化する。
  3. **スタイル計算のキャッシュ**: `StyleIndex` を再利用し、ホバー等の再計算はスタイルツリー全体を再評価する（dirty-subtree の増分スタイリングは行わない）。`compute_styles_reusing` は等価な `Arc<ComputedStyle>` を共有し、`StyleDiff` / `diff_style_trees_with_nodes` が計算スタイル差分を `Unchanged` / `PaintOnly` / `LayoutAffecting` に分類する。カスタムプロパティの構造的等価性は弱参照キャッシュで高速化する。可視タブのホバーは 50 ms ティックを待たず即時ウェイクするが、計算スタイルが不変ならレイアウト/ペイントを省略し、ペイント専用差分は `LayoutTree::update_styles_paint_only` で再レイアウトせずスタイルを差し替えて旧 / 新視覚境界のタイルだけ無効化する。

### 3.4 カスケードと `ComputedStyle` 省メモリ設計
- **適用優先順**:
  1. User-Agent Stylesheet（ブラウザ内蔵の HTML 標準スタイル：`ua.css`）
  2. Blocker Cosmetic Stylesheet（広告非表示 `display: none !important`）
  3. Author Stylesheets（`<link>`, `<style>`, `style="..."`）— Origin / `!important` / Layer / Specificity `(id, class, tag)` / Source Order 順
- **`ComputedStyle` の構造分離（Copy-on-Write 共有）**:
  - 全プロパティを 1 つの巨大構造体に平坦に置くと 1 ノードあたり 500〜1000 バイト消費し、1 万ノードで 10MB 近くなる。
  - **InheritedGroup（親から継承される `Arc<InheritedStyle>`：フォント、色、行間、text-align 等）** と **Box/ResetGroup（`Arc<BoxStyle>`, `Arc<FlexStyle>`, `Arc<BackgroundBorderStyle>`）** に分割し、デフォルト値や親と同じ値は `Arc::clone` で共有する。これにより実効メモリを約 1/5〜1/10 に削減する。

---

## 4. レイアウトエンジン（`browser-layout`）

レイアウトは **2 段階（Box Tree 生成 → Fragment / ジオメトリ計算）** で構成する。

### 4.1 Box Tree 生成
- `display: none` のサブツリーは Box を生成しない。
- `::before` / `::after` 擬似要素（`content` プロパティあり）を匿名子ボックスとして生成する。`content: ""` でも空の疑似ボックスを生成し、背景・ボーダー・パディングを描画できる。`none`/`normal` と未対応疑似要素は生成しない。
- Block コンテナ内に Block と Inline が混在する場合は **Anonymous Block Box** を自動挿入する（CSS 2.1 準拠）。Flex/Grid アイテムのブロック化後にも混在インライン子の正規化を行う。
- ブロック子を未知のインライン要素内に含む場合は、匿名ブロック分割相当として包含ブロック幅でレイアウトする。インライン要素の絶対配置子はインラインフラグメント矩形を包含ブロックにする。
- テキストボックスは親の `position`/`float` を継承せず、独立した abspos としてスキップされない。すべての Box はアリーナ `Vec<LayoutBox>` に格納する。
- `<iframe>` / `<frame>` は置換リーフ（`is_frame_tag`）として子ボックスを生成しない。`iframe` の既定サイズは 300×150 CSS px（`width` / `height` 属性と CSS で上書き可能）、`frame` は frameset セル矩形がサイズを与える。`LayoutTree::frame_local_point` / `frame_content_rect` が親座標から子 content box ローカル座標・content rect を返す。
- **frameset レイアウト（`browser-layout/src/frameset.rs`）**: ルート frameset はビューポート全体（未ズーム CSS px）を埋め、入れ子 frameset は割り当てセル内で再帰分割する（深さ上限 32、1 属性最大 256 トラック）。`rows` / `cols` は裸の数値と `Npx` を絶対長、`N%` を割合、`*` / `N*` を重み付き star として解釈し、両方指定時は 2D グリッドへ `frame` / `frameset` を文書順（行優先）に割り当てる。トラック解決は Chrome 互換で、fixed → percent → star の順に確保し、余剰は percent トラック優先・次に fixed トラックへ比例配分する（全裸数値の `cols="18,82"` は 18% / 82%、混在の `cols="100, 50%, *"` は 100px を固定維持）。`border`（既定 1px、`frameborder="0"` で 0）と `framespacing`（最大 64px）は列間・行間の分離線としてセルから差し引く。`frame` の content box（セルから border/padding を除く）が子ビューポートになる。

### 4.2 レイアウトアルゴリズム実装計画

| アルゴリズム | マイルストーン | 主な仕様範囲 |
| --- | --- | --- |
| **Block Formatting Context (BFC)** | M1 | 幅解決（`auto`, `%`, `px`, `em`, `rem`, `vw`/`vh`, `calc()`, `min/max/clamp/env`, モダン単位）、垂直マージン相殺（Margin Collapsing）、`min/max-width/height`、`box-sizing: border-box / content-box`、クリップを考慮した `content_size` |
| **Inline Formatting Context (IFC)** | M1〜M2 | 行ボックス分割、インライン要素のパディング/ボーダー、テキストシェーピング連携、**Unicode UAX #14 行分割（日本語禁則処理・英単語折返し）**、`white-space`（`normal`, `pre`, `pre-wrap`, `nowrap`）、`text-align`、`text-indent`、`vertical-align`、`inline-block`、置換要素（`<img>`, `<input>`, インライン `<svg>`） |
| **Positioned Layout** | M2 | `position: relative`, `absolute`, `fixed`, `sticky`（簡易版）、`top/right/bottom/left`/`inset`、`z-index`、Containing Block 解決（インライン包含ブロック含む） |
| **Flexbox (CSS Flexible Box L1)** | M2 | `flex-direction`, `flex-wrap`, `flex-flow`, `justify-content`, `align-items`, `align-self`, `align-content`, `flex-grow`, `flex-shrink`, `flex-basis`, `gap`, `order`、自動 min-content 最小値、実測クロスサイズ |
| **Float & Clear** | M2 | `float: left/right`, `clear: left/right/both`（Wikipedia・旧来ブログの回り込み表示に必須） |
| **Table Layout** | M3 | `display: table / table-row / table-cell`, `border-collapse`, 列幅自動配分、`colspan` / `rowspan` |
| **CSS Grid** | M4 | `grid-template-columns/rows/areas`, `grid-template`, `fr`, `px`, `%`, `repeat()`, `minmax()`, `auto-fit`, `gap`, 数値/負値/span の `grid-area`/`grid-column`/`grid-row`、auto トラックの min-content ベースと max-content 伸長・auto stretch、`aspect-ratio` |
| **Frameset / Frame** | ADR-0007 | `frameset` の `rows`/`cols` 2D グリッド（絶対長・`%`・重み付き `*`）、Chrome 互換トラック配分、`border` / `frameborder` / `framespacing` 近似、`frame` セル配置、`iframe` 既定 300×150、子 content box と親 zoom の分離 |

### 4.3 再レイアウトの範囲と制約
- 現在は dirty-subtree のホバー増分スタイリングを行わない。`StyleIndex` を再利用し、ホバー等のスタイル変更時はスタイルツリー全体を再評価する。可視タブではホバー変更を 50 ms ティック待ちせず即時ウェイクし、ポインタ移動バーストは合流させる。計算スタイルが不変ならレイアウト/ペイントをスキップする。ペイント専用差分（色 / 背景 / 枠色・線種 / box-shadow / outline / text-decoration / opacity / z-index / transform 等）は `LayoutTree::update_styles_paint_only` がボックス / テキスト / マーカーの `Arc<ComputedStyle>` を差し替えて `PaintOnlyUpdate::{Partial, Full, Unsupported}` と旧 / 新視覚境界を返す。`VisualViewport`（`root(scroll)`/`frame(scroll)`）をペイント専用更新・視覚行列/境界・`frame_content_matrix`・選択矩形・`visual_rect_for_node_rect` に通す。opacity/z-index は変換付き `subtree_visual_bounds`、transform 変更は `node_visual_matrix`/`box_visual_matrix`（祖先/自身の変換行列、transform-origin、内部スクロール変換、クリップ脱出補償、box-shadow/outline/テキスト断片/マーカー、入れ子 transform、インライン断片）で旧 / 新サブツリー境界を計算し、`box_visual_matrix` は painter の transform/clip スタックを反映して sticky/fixed 変換（実効スクロール反転、フレーム内レイアウトは自ビューポートスクロール）・ローカル空間のクリップ脱出補償・回転/スキューされたクリップ脱出絶対配置を解決、`subtree_visual_bounds` は sticky/fixed 子孫で打ち切らず、防御上限は 65,536 box / 深さ 2048（box tree 最大深さ 1024）。ルートホバーは再レイアウトせず display list を部分再構築して旧 / 新矩形のタイルだけを無効化、オフスクリーンタイルを保持する。背景画像 URL の変更は `PageImageResolver`/`FrameImageResolver` で変更ボックスの画像情報を再解決して再レイアウトなしで反映する。ホバー専用 CSS `background-image: url(...)` は `DocumentImageLoader` が parsed `sheets` + media context を受け取り、`load_backgrounds` が computed style に加えて `background`/`background-image` 宣言（`collect_background_urls`）を `@media` でフィルタして先読みし、`MAX_BACKGROUND_IMAGES` 共有・重複/失敗 URL 除外・CSP・キャンセル・ブロッカー/キャッシュを適用する（ホバー時の fetch なし。`var(--x)` カスタムプロパティ URL・ロード後 adopted stylesheet は未解決、`@container` ルールは無条件に先読みされ余分な fetch のみ）。ルート/子ローダは sheets を渡し、`child_refresh_images` は `doc.sheets` を渡す。hit testing は更新済みボックススタイルを消費し、display list 再構築時にオーバーレイ層を破棄する。変更 html/body キャンバス、非平行移動 transform とクリップ脱出スクロール補償の併用、不正ジオメトリ、上限超過は `Full` へフォールバックし、レイアウト影響差分は従来どおり全再レイアウトする。ルートフォーカスは `pending_focus_generation`/`pending_root_focus_generation`・`recompute_focus_styles`（`:focus` を使う stylesheet がなければ省略、計算スタイル再利用）・`rebuild_layout_after_style_change` + `LayoutTree::visual_diff_rects` で処理し、ペイント専用フォーカスは再レイアウトなし、レイアウト影響フォーカスは有界矩形または structural/canvas/>256 changed boxes/未解決で全体フォールバックする（ポインタ/キー/Tab/tick/子フォーカスへ配線、JS `element.focus()` は `load.rs` で追跡）。
- リサイズはフルレイアウト/ラスタライズで、GitHub では約 1 秒かかることがある。古いジオメトリのフレームは拒否され、合流後のリサイズフレームが届くまでページ領域が一時的に空白になることがある（旧 `last_frame` は内部的に保持されても不一致ジオメトリでは提示しない）。
- `aspect-ratio` は置換要素と片軸が確定したボックスに適用し、`object-fit` は `object-position` なしで画像をフィットする。`box-shadow` は近似ブラー/角丸インセット、`outline` はアウトラインとして描画する。`text-overflow: ellipsis` は 1 行の溢れに省略記号を付ける。
- 子フレームのレイアウトは `viewport = frame content rect`、`zoom = 1.0`、`MediaContext` も content rect 基準で行う（親の全体ズームは親 display list の transform が子にも掛かるため、子側で再適用しない）。content rect の変化が 0.5px 未満なら子の再レイアウトを省略する。子スクロール / ペイント専用ホバー / 選択ドラッグと解除 / 子ローカル JS リアルムの要素スクロール / 子コントロール・キーボード・テキスト・ファイル編集は、入れ子フレーム content matrix（`frame_content_matrix`）・祖先/ルート transform・子ビューポートクリップを通して写像したフレーム矩形の部分 display list / タイル無効化を使う（`map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決。レイアウトエンジンは子レイアウトを zoom 1.0 で構築、写像ヘルパは単体テスト済み、統合テストはルート 200% zoom をカバー。クリップ外の子矩形は `Rect::ZERO` でタイル保持しつつ display list を再構築してオーバーレイキャッシュを破棄。`apply_rect_composition`/`apply_child_rect_composition` がルート矩形 + 子変更を合流。非可逆/未解決 transform、欠落ジオメトリは全体フォールバック）。子ナビゲーション/ロード完了（`navigate_child_frame_events`）・子フラグメントスクロール（`navigate_child_fragment`）・lazy ロード/trim（`check_lazy_frames_and_trim` は変更 `FrameId` を返す）・子/ルートフォーカス変更は、ルートのレイアウト/検索/ジオメトリが解決する場合に部分無効化する。子の再レイアウト / JS・ルート DOM 変更 / 未解決ジオメトリ / `repaint_composed` フォールバック（限定済み）/ 非表示タブのフォーカス要求は `invalidate_frame_composition()` で親 display list・overlay layer・タイルキャッシュを全体リセットする。
- `overflow: auto/scroll` コンテナは内部スクロールに対応する。レイアウトは各コンテナのスクロール可能オーバーフロー（padding box 基準、ネストしたクリップと abs/fixed のクリップ脱出を考慮）を計算し、`LayoutTree` は `NodeId -> Point` の現在オフセットを保持する。エンジンはルートの `PageEngine.inner_scroll` と子フレームの `FrameDocument.inner_scroll` でオフセットを永続化し、リサイズ / 再レイアウト時にクランプ、ナビゲーションでリセットする。ペイントは padding box の `PushClip` の内側で `PushTransform(-scroll)` を発行し、絶対 / 固定ボックスがクリップを脱出する場合は補正する。ヒットテスト、テキスト位置 / 選択、検索ハイライトの描画も同じオフセットを反映する。内部スクロールの変化は対象子孫のシフトを増分更新し、内部スクロール / 子フレームスクロール / 検索次移動の自動スクロール / 子ローカル JS リアルムの要素スクロールの変化は display list を再構築しつつ影響コンテナ / フレーム内容矩形と旧 / 新検索ハイライト矩形のタイルだけを無効化する（それ以外のタイルキャッシュは保持）。内部スクロール矩形は `node_visual_bounds`、子フレーム矩形は変換対応 `root_frame_viewport_rect` で写像し、`rebuild_display_list_after_scroll` は transform レイアウトを一律拒否しない（子ローカル JS スクロールもルート CSS transform 下で写像したルートフレームビューポート矩形で部分無効化）。子矩形は `map_child_rect_through_frame` が sticky/fixed 祖先と任意の子レイアウト zoom を解決し、クリップ外は `Rect::ZERO` でタイル保持。子ナビゲーション/ロード完了（`navigate_child_frame_events`）・子フラグメントスクロール（`navigate_child_fragment`）・lazy ロード/trim（`check_lazy_frames_and_trim` は変更 `FrameId` を返す）・子/ルートフォーカス変更は、ルートのレイアウト/検索/ジオメトリが解決する場合に部分無効化する。JS/ルート DOM 変更、未解決ジオメトリ（ルート選択/display list を含む）、`repaint_composed` フォールバック（placeholder/未ロード子フォーカス解除と子クリック stale-child フォールバック向けに限定）、非表示タブのフォーカス要求、非可逆/未解決 transform、境界未解決時は全体再構築にフォールバックする。ホイール / トラックパッドはポインタ下の最も内側のスクロールコンテナから祖先コンテナ、最後にページ（子フレームでは親フレームへ）へ残差分をチェインする。スクロールバーはオーバーレイ描画（太さ 10 CSS px、つまみ最小 20 px、つまみ長はスクロールポート / コンテンツ比に比例）で、レイアウト領域を消費せずスクロールタイルにも焼き込まれない専用オーバーレイパスで描画する。ルート / 子フレームのページと内部コンテナに対応し、`overflow: auto` は内容が収まれば非表示、`overflow: scroll` は常時表示する。つまみドラッグとトラッククリック（1 ビューポート分ページ移動）に対応し、スクロール時は `scroll` イベントを発火する。スクロールバーヒットは `LayoutTree::scrollbar_snapshot` の O(1) 空高速パスと、layout epoch / ページスクロール / 内部スクロール revision / 子フレームの layout・スクロール・ロード・owner をキーとするエンジンキャッシュを使う。選択ドラッグのテキスト位置は y ソート済み `TextHitIndex`（スクロール revision キー、prefix-max 枝刈り、線形走査と同じ距離・fragment 順 tie-break）で探索する。制約: CSS スクロールバースタイル（`scrollbar-color` / `scrollbar-width` / `::-webkit-scrollbar`）非対応、ホバー / アクティブ状態・角丸つまみ・矢印ボタンなし、トラッククリックはつまみジャンプではなく 1 ビューポート分ページ移動、回転 / スキューされたコンテナは軸平行近似、ルートページのスクロールバー表示はページの `max_scroll` に従い `html` / `body` の `overflow: hidden` を参照しない。`overflow: hidden/clip` はスクロール不可。JS の `Element.scrollTop` / `scrollLeft` / `scrollTo()` / `scrollBy()` / `scroll()` は各文書（ルート / 子フレーム）の内部スクロールオフセットへ接続し、クランプ後にレイアウトと display list を更新して内部コンテナの `scroll` イベントを発火する。検索の初期移動と次 / 前移動は一致箇所を含む内部コンテナ（親フレームの内部コンテナを含む）を可視になるよう自動スクロールする。内部スクロールオフセットは `TabSnapshot.inner_scroll` / `SessionHistoryEntry.inner_scroll` / `FrameHistoryEntry.inner_scroll` としてスナップショット・セッション保存・履歴に保存し、復元時に接続ノードとスクロール範囲を検証してクランプする。ページスクロールの変化は文書をターゲットにした `scroll` イベント（`bubbles: true` で `window` にも到達、要素の内部スクロールは非バブル）として合流・上限付きで発火し、履歴 / フラグメント復元でも実際にオフセットが変わった場合のみ発火する。`Element.scrollIntoView()` は `LayoutTree::scroll_offsets_to_reveal_with` で祖先の内部コンテナを指定の `block` / `inline` 配置に合わせ、ページと（子フレームでは）親コンテナ / 親フレームもスクロールする。検索の自動スクロールは変更された内部コンテナの `scroll` イベントを発火する。`scrollWidth` / `scrollHeight` は `clientWidth/Height + max_inner_scroll`、`documentElement` / `body` は `content_size`（クライアントサイズ以上）を返す。
- CSS keyframes / animation timeline は未対応で、アニメーションは静的状態で描画する。

---

## 5. ペイント・DisplayList・ラスタライズ（`browser-gfx`）

### 5.1 DisplayList（描画命令列）
レイアウト結果（Fragment Tree）を CSS 2.1 Appendix E の描画順（Stacking Context: 背景 → 負の z-index → 通常フローブロック → Float → インライン/テキスト → 正の z-index）に従って平坦な命令列 `DisplayList` へ変換する。

```rust
pub enum DisplayItem {
    PushClip { rect: Rect, border_radius: BorderRadii },
    PopClip,
    PushOpacity { alpha: f32 },
    PopOpacity,
    PushTransform { matrix: Affine2D },
    PopTransform,
    PushSticky { normal_rect: Rect, containing_rect: Rect, insets: StickyInsets, viewport: Size },
    PopSticky,
    PushFixed,
    PopFixed,
    PushViewport { viewport: Size, scroll: Point },
    PopViewport,
    DrawFrame { node: NodeId, content_rect: Rect },
    FillRect { rect: Rect, color: Color, border_radius: BorderRadii },
    FillGradient { rect: Rect, border_radius: BorderRadii, gradient: GradientSpec },
    StrokeBorder { rect: Rect, widths: EdgeSizes, colors: BorderColors, styles: BorderStyles, radii: BorderRadii },
    BoxShadow { rect: Rect, offset: Point, blur: f32, spread: f32, color: Color, inset: bool },
    BoxShadowRounded { rect: Rect, offset: Point, blur: f32, spread: f32, color: Color, inset: bool, border_radius: BorderRadii },
    SubList(Arc<DisplayList>),
    DrawText { origin: Point, text: Arc<str>, style: Arc<TextStyle> },
    DrawImage { dest: Rect, image_id: ImageId, sampling: ImageSampling },
    Scrollbar { axis: ScrollbarAxis, track: Rect, port: f32, max_scroll: f32, scroll: f32 },
    ViewportScrollbar { axis: ScrollbarAxis, track: Rect, port: f32, max_scroll: f32 },
}
```

- **フレームの埋込**: `browser-layout/src/paint.rs` は `iframe` / `frame` の装飾を描いた後、`DisplayItem::DrawFrame { node, content_rect }` を親の transform / opacity / clip の内側に出力する（`browser-layout` は子 display list を知らない）。子の display list は `Arc<DisplayList>` で保持し、`DrawFrame` を持たない葉フレームは `DisplayItem::SubList(Arc::clone(&doc.display_list))` で項目を clone せず参照する。フレームを持たないルートは `expand_root_frames` が項目を move して再利用し、非葉フレームは自身のリストを全 `DrawFrame` で `SubList` セグメントに分割して項目を move 再利用し、各セグメントと各 `DrawFrame` を開いている clip / transform / opacity / viewport / sticky / fixed マーカーの balanced なコピー（外側から内側の push、逆順の pop）でラップする（paint 順、overlay 抽出、`StaticOnly`/`ScrollbarsOnly`、hit testing、項目予算、serde を維持）。正確な出力項目数見積り、最大深さ 1024、展開上限 `min(256 * len + 16_384, 1_000_000)`、リスト末尾の未閉スコープは末尾で閉じる（描画結果不変）、深さ 0 の余剰 pop は balanced 区間間の verbatim バリア、種類不一致のスコープのみ項目単位 clone にフォールバックする。`DisplayList` は `has_scrollbar_items`（`Scrollbar` / `ViewportScrollbar` / `SubList` を再帰走査）を `OnceLock` にキャッシュする（serde 非対象、clone / 変更時に無効化）。エンジンの `expand_root_frames` が `DrawFrame` を次の形へ再帰展開する（深さ上限 8）:
  ```text
  PushClip { rect: content_rect }
  PushViewport { viewport: content_rect.size(), scroll: child.scroll }
  PushTransform { matrix: translate(content_rect.x, content_rect.y) }
  ... child.display_list.items（子の PushViewport を含む）...
  PopTransform
  PopViewport
  PopClip
  ```
  未ロード・lazy 待機・失敗フレームは同じ clip の下に有界の placeholder（`FillRect` + `DrawText`）を出力し、展開後の項目数が上限を超えた場合は残りを placeholder に落とす。overlay 抽出（`build_overlay_display_list`）は `SubList` を再帰し、sticky/fixed がどこにもなければ割り当て前に `None` を返す。ラスタライザの `PushViewport` は子ビューポートのローカル座標系を確立して `translate(-scroll)` を適用し、内側の `PushFixed` は子スクロールだけを打ち消し、`PushSticky` は子ビューポートと子スクロールでオフセットを計算する。`PushViewport` / `PushFixed` / `PushSticky` はビューポートスタックで管理し、`RenderPass::StaticOnly` は子の fixed/sticky もスキップする。`DrawFrame` 自体はラスタライザでは no-op。`overflow: auto/scroll` の内部スクロールは padding box の `PushClip` 内に `PushTransform(-scroll)` を出力し、コンテナ内の sticky はスクロールポート基準のオフセットを事前計算した `PushTransform` として描画する。

### 5.2 ビューポートカリングとタイルラスタライズ
- 縦に長いページ全体を 1 枚の巨大ビットマップに描くと数十〜数百 MB のメモリを消費する。
- **固定サイズタイル（256×128 物理ピクセル）単位でラスタライズ**し、可視タイルグリッド最大 + 予備 2 行をクランプした 64–256 MiB の適応 LRU 予算で画面外タイルを破棄する。`sticky`/`fixed` はタイルに焼き込まず、キャッシュしたオーバーレイ層として合成する。
- **親タイルキャッシュ所有**: `ScrollTileCache` はタブの `PageEngine` に 1 つだけ存在し、子フレームは独自のタイルキャッシュや `RenderedFrame` を持たない。子 display list は親の `DrawFrame` 展開で親 display list に埋め込まれ、親のラスタライザが 1 回だけ描画する。子スクロールはフレーム内容矩形のタイルだけを無効化し、それ以外のタイルキャッシュは保持する（安全でない場合は全体リセット）。子の可視性変化・再レイアウト・ナビゲーション・lazy 変化は親のタイルキャッシュ / overlay layer を全体リセットする。
- オーバーレイ層キャッシュは不透明領域のみを `OverlayLayer::parts` に保存し、半透明の切り抜き領域は `OverlayLayer::direct` に記録して既存フレーム画素へ直接描画する（`composite_overlay_layer_with_list`）。これにより半透明テキスト/グリフの逐次ブレンド丸めをフル描画と一致させつつ、不透明スコープは従来どおりキャッシュする。ラスタライザは回転/スキューされたクリップのマスクを実際の変換パス溢れ量でパディングし（上限 `MAX_CLIP_MASK_PAD`）、回転/スキュー形状は `MAX_SHAPE_SCRATCH_PIXELS` 以内なら形状境界だけに依存するタイル非依存スクラッチへ描画する（超過時はクリップ済みスクラッチへフォールバック）。スクロールフレームの `ScrollTileCache::assemble` とフルペイント（`Rasterizer::render_into` + `frame_dimensions`、`render_full_frame_with_pool`）はタブ内フレームバッファプール（最大 4 本 / 64 MiB 保持、単体 256 MiB / 64 MiPixel RGBA8 上限。64 MiB 超は単体プールとして受け入れ、非表示タブは保持、リサイズで可視/非表示とも破棄、サスペンド/終了で破棄）を再利用する。リージョン/タイル/オーバーレイ/レイヤー描画とエンジン保持の `last_frame` clone は通常割り当てのまま。
- 描画バックエンドは初期フェーズで `tiny-skia`（CPU SIMD 最適化済み 2D パス・矩形・角丸・クリップ描画）+ `softbuffer`（OS ウィンドウへのゼロコピーに近いブリット）を採用する（[ADR-0003](./adr/0003-rendering-backend.md)）。
- レンダリング抽象トレイト `CanvasBackend` を設けることで、将来的に `vello` / `wgpu` 等の GPU バックエンドへ差し替え可能とする。

### 5.3 テキスト＆フォントパイプライン
- **システムフォント利用（バンドルフォントなし）**: `fontdb` を用いて Linux（fontconfig）および macOS（CoreText / システムフォントディレクトリ）からフォントを探索・フォールバック（欧文 → 日本語フォント → 絵文字）する。インライン SVG の resvg も `text` + `system-fonts` 機能でシステムフォントを使用する。OS フォントディレクトリの走査はプロセス全体の `SYSTEM_FONT_TEMPLATE`（`browser-gfx/src/text.rs`）が初回 1 回だけ行い、各タブの `TextEngine` は fontdb/ファミリメタデータを clone して遅延初期化する。タブごとの `FontSystem` は Web フォント登録がタブ単位のフォント DB を変更するため共有せず、完全共有はロック/オーバーレイとクロスタブ漏洩・競合のリスクがあるため行わない。
- **Web フォント**: `@font-face` の WOFF1・WOFF2（`wuff 0.2.10`）・生 TTF/OTF を `TextEngine` に登録し、`local()` はインストール済みフォントのファミリ/PostScript 名へエイリアスする。WOFF2 はヘッダの `totalSfntSize` を展開前に検証し、`memory.web_font_cache_mb`（デフォルト 8 MiB）で上限を設ける。フルネーム（ID4）と weight/style 記述子は未対応。登録済み Web フォントは resvg には渡さない。
- **テキストシェーピング**: `cosmic-text`（内部で `rustybuzz` + `swash` + `fontdb` を統合）または `rustybuzz` + `swash` 直接利用により、カーニング・リガチャ・CJK・絵文字・双方向テキスト（BiDi 基本）を正確に処理する。
- **グリフキャッシュ**: `(FontId, GlyphId, SubpixelBin, FontSizePx)` をキーとする LRU アトラス／ビットマップキャッシュ（上限 **8 MB**）。

### 5.4 画像・背景・SVG パイプライン
- **対応フォーマット**: PNG, JPEG, WebP, GIF（`image` クレート群の最小フィーチャのみ有効化）、インライン `<svg>`（`browser-gfx` の `svg` 機能で resvg を採用）。インライン SVG はレイアウト上は置換リーフとして扱い、`<text>` はシステムフォント、ルート `currentColor` は文書側の計算色を利用する。外部文書 CSS・登録済み Web フォントは resvg に渡さず、外部 href 解決も無効化する。
- **背景**: グラデーション（linear/radial/repeating）と URL 画像を描画し、repeat/size/position に対応する。hover で `background-image: url(...)` が変わる場合は、ロード済みの URL を `PageImageResolver`/`FrameImageResolver` で再解決して再レイアウトなしで表示する。ホバー専用 URL は `DocumentImageLoader` が parsed `sheets` + media context を受け取り、`load_backgrounds` が `background`/`background-image` 宣言（`collect_background_urls`）を `@media` でフィルタして先読みし、`MAX_BACKGROUND_IMAGES` 共有・重複/失敗 URL 除外・CSP・キャンセル・ブロッカー/キャッシュを適用する（ホバー時の fetch なし。`var(--x)` カスタムプロパティ URL・ロード後 adopted stylesheet は未解決、`@container` ルールは無条件に先読みされ余分な fetch のみ）。複数レイヤーは現在 1 組の repeat/size/position を共有し、レイヤーごとのロングハンドや `background-clip`/`background-origin` は未対応。`body` の `background` 属性は presentational hint として `background-image: url(...)` に写像し、`html` が透明で `body` に背景がある場合はビューポート全面へキャンバス伝播させる（古典的フレームページの背景用の近似）。
- **メモリ上限付きデコードキャッシュ**:
  - ネットワークから取得した圧縮バイト列は HTTP キャッシュに置き、デコード済み RGBA ピクセルは `ImageCache`（グローバル上限 **32 MB** LRU）に保持する。
  - 異常に大きい画像（例: 展開後 64 MB 超過、または 16384x16384 超過）はデコード前にヘッダ検査で拒否またはダウンサンプルし、OOM を防止する。
- **Canvas 2D**: JS のピクセルバッファは `ImageId` にコミットされ、`DrawImage` としてレイアウト / ペイントへ合成される（`toDataURL` / `toBlob` / `Path2D` / `getTransform` / `reset` / `createPattern`、簡易ビットマップ文字、WebGL は未対応）。
