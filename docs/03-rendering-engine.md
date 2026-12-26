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
- WHATWG の主要 Insertion Modes（`Initial`, `BeforeHtml`, `BeforeHead`, `InHead`, `AfterHead`, `InBody`, `Text`, `InTable`, `InTableBody`, `InRow`, `InCell`, `AfterBody`）を実装する。
- **実用上必須のエラー回復**:
  - 閉じタグ省略（`<p>`, `<li>`, `<dt>`, `<dd>`, `<tr>`, `<td>`, `</head>`, `</body>`）の自動クローズ。
  - Void 要素（`meta`, `link`, `img`, `br`, `hr`, `input`, `source`, `area`, `base`, `col`, `embed`, `param`, `track`, `wbr`）の扱い。
  - 簡易 Adoption Agency Algorithm（`<b><i>text</b></i>` のような交差インラインタグ修復）。
- **外部リソース発見フック**:
  - `<link rel="stylesheet">`, `<img src="...">`, `<link rel="icon">`, `<script src="...">`（JS有効時）をパース中に発見したら、ツリー構築完了を待たずに並列プリフェッチ要求を `browser-net` へ発行する。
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
  3. **スタイル計算のキャッシュ**: `StyleIndex` を再利用し、ホバー等の再計算はスタイルツリー全体を再評価する（dirty-subtree の増分スタイリングは行わない）。カスタムプロパティの構造的等価性は弱参照キャッシュで高速化する。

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

### 4.3 再レイアウトの範囲と制約
- 現在は dirty-subtree のホバー増分スタイリングを行わない。`StyleIndex` を再利用し、ホバー等のスタイル変更時はスタイルツリー全体を再評価する。計算スタイルが不変ならレイアウト/ペイントをスキップし、ホバー変更はティックに合流させるが、大規模 CSS ページでは数百 ms かかることがある。
- リサイズはフルレイアウト/ラスタライズで、GitHub では約 1 秒かかることがある。古いジオメトリのフレームは拒否され、合流後のリサイズフレームが届くまでページ領域が一時的に空白になることがある（旧 `last_frame` は内部的に保持されても不一致ジオメトリでは提示しない）。
- `aspect-ratio` は置換要素と片軸が確定したボックスに適用し、`object-fit` は `object-position` なしで画像をフィットする。`box-shadow` は近似ブラー/角丸インセット、`outline` はアウトラインとして描画する。`text-overflow: ellipsis` は 1 行の溢れに省略記号を付ける。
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
    FillRect { rect: Rect, color: Color, border_radius: BorderRadii },
    StrokeBorder { rect: Rect, widths: EdgeSizes, colors: EdgeColors, styles: EdgeStyles, radii: BorderRadii },
    BoxShadow { rect: Rect, offset: Point, blur: f32, spread: f32, color: Color, inset: bool },
    DrawText { origin: Point, glyphs: Arc<ShapedGlyphRun>, color: Color, decorations: TextDecorations },
    DrawImage { dest: Rect, image_id: ImageId, sampling: ImageSampling },
}
```

### 5.2 ビューポートカリングとタイルラスタライズ
- 縦に長いページ全体を 1 枚の巨大ビットマップに描くと数十〜数百 MB のメモリを消費する。
- **固定サイズタイル（256×128 物理ピクセル）単位でラスタライズ**し、可視タイルグリッド最大 + 予備 2 行をクランプした 64–256 MiB の適応 LRU 予算で画面外タイルを破棄する。`sticky`/`fixed` はタイルに焼き込まず、キャッシュしたオーバーレイ層として合成する。
- 描画バックエンドは初期フェーズで `tiny-skia`（CPU SIMD 最適化済み 2D パス・矩形・角丸・クリップ描画）+ `softbuffer`（OS ウィンドウへのゼロコピーに近いブリット）を採用する（[ADR-0003](./adr/0003-rendering-backend.md)）。
- レンダリング抽象トレイト `CanvasBackend` を設けることで、将来的に `vello` / `wgpu` 等の GPU バックエンドへ差し替え可能とする。

### 5.3 テキスト＆フォントパイプライン
- **システムフォント利用（バンドルフォントなし）**: `fontdb` を用いて Linux（fontconfig）および macOS（CoreText / システムフォントディレクトリ）からフォントを探索・フォールバック（欧文 → 日本語フォント → 絵文字）する。インライン SVG の resvg も `text` + `system-fonts` 機能でシステムフォントを使用する。
- **Web フォント**: `@font-face` の WOFF1・WOFF2（`wuff 0.2.10`）・生 TTF/OTF を `TextEngine` に登録し、`local()` はインストール済みフォントのファミリ/PostScript 名へエイリアスする。WOFF2 はヘッダの `totalSfntSize` を展開前に検証し、`memory.web_font_cache_mb`（デフォルト 8 MiB）で上限を設ける。フルネーム（ID4）と weight/style 記述子は未対応。登録済み Web フォントは resvg には渡さない。
- **テキストシェーピング**: `cosmic-text`（内部で `rustybuzz` + `swash` + `fontdb` を統合）または `rustybuzz` + `swash` 直接利用により、カーニング・リガチャ・CJK・絵文字・双方向テキスト（BiDi 基本）を正確に処理する。
- **グリフキャッシュ**: `(FontId, GlyphId, SubpixelBin, FontSizePx)` をキーとする LRU アトラス／ビットマップキャッシュ（上限 **8 MB**）。

### 5.4 画像・背景・SVG パイプライン
- **対応フォーマット**: PNG, JPEG, WebP, GIF（`image` クレート群の最小フィーチャのみ有効化）、インライン `<svg>`（`browser-gfx` の `svg` 機能で resvg を採用）。インライン SVG はレイアウト上は置換リーフとして扱い、`<text>` はシステムフォント、ルート `currentColor` は文書側の計算色を利用する。外部文書 CSS・登録済み Web フォントは resvg に渡さず、外部 href 解決も無効化する。
- **背景**: グラデーション（linear/radial/repeating）と URL 画像を描画し、repeat/size/position に対応する。複数レイヤーは現在 1 組の repeat/size/position を共有し、レイヤーごとのロングハンドや `background-clip`/`background-origin` は未対応。
- **メモリ上限付きデコードキャッシュ**:
  - ネットワークから取得した圧縮バイト列は HTTP キャッシュに置き、デコード済み RGBA ピクセルは `ImageCache`（グローバル上限 **32 MB** LRU）に保持する。
  - 異常に大きい画像（例: 展開後 64 MB 超過、または 16384x16384 超過）はデコード前にヘッダ検査で拒否またはダウンサンプルし、OOM を防止する。
- **Canvas 2D**: JS からはピクセルバッファとして利用できるが、現在はレイアウト/ペイントに合成されない。簡易ビットマップ文字のみ提供し、WebGL は未対応。
