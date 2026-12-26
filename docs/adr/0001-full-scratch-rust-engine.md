# ADR-0001: Rust によるフルスクラッチエンジン採用と外部基盤クレートの境界

- **ステータス**: Accepted
- **日付**: 2026-12-26

## コンテキスト

Linux / macOS（将来 Windows）向けに、Chromium 系のメモリ消費を避けられる軽量・軽快な実用ブラウザを構築する。
レンダリングエンジンの選択肢として以下の 3 案がある：
1. OS 標準 WebView（WebKitGTK / WKWebView）のラッパー
2. 既存独立エンジン（Servo 等）の組込み
3. Rust によるフルスクラッチエンジン自作（HTML/CSS/Layout/Paint）

プロジェクト方針として **Rust によるフルスクラッチ実装** を選択する。ただし「すべてを OS システムコールからゼロ自作する」と TLS・画像デコード・フォントラスタライズだけで膨大な工数とセキュリティリスクが発生するため、「自作する領域」と「外部クレートに委譲する領域」の明確な境界定義が必要である。

## 決定

1. **ブラウザのコア領域はすべて Rust で完全フルスクラッチ実装する（既存パーサ/レイアウトクレート不使用）**：
   - HTML5 トークナイザ＆ツリービルダー（`browser-html` — `html5ever` 等は使わない）
   - Arena ベース DOM（`browser-dom`）
   - CSS3 トークナイザ、パーサ、セレクタマッチャ、カスケード、ComputedStyle（`browser-css` — `cssparser` / `selectors` / `lightningcss` 等は使わない）
   - レイアウトエンジン（Block/Inline/Flexbox/Positioned/Float/Table/Grid）（`browser-layout` — `taffy` 等は使わない）
   - Paint / DisplayList（`browser-engine`, `browser-gfx`）
   - 広告・トラッカーブロッカーエンジン（`browser-blocker`）
   - ミニマル Browser Chrome UI（`browser-ui`）
   - ※ これにより、既存ライブラリ固有の中間ツリーや文字列ラッパー（`Tendril` 等）を排除し、トークン解析から単一 `Vec` Arena + `Atom(u32)` へのゼロコピー直結・省メモリ・高速キャッシュ局所性を最大化する。
2. **以下の低レイヤ基盤のみ実績ある軽量 Rust クレートを使用する**：
   - 暗号/TLS/HTTP 転送（`rustls`, `hyper`, `tokio`）— 暗号の自作はセキュリティ上厳禁
   - テキストエンコーディング（`encoding_rs`）
   - システムフォント探索＆OpenType シェーピング（`cosmic-text` / `fontdb` + `rustybuzz` + `swash`）— 日本語/CJK・複雑文字の実用表示に不可欠
   - 画像フォーマットデコード（`image` 最小フィーチャ）
   - ウィンドウ＆2D ラスタ転送（`winit`, `softbuffer`, `tiny-skia`）
   - SQLite 永続化（`rusqlite` bundled）
3. コアエンジンクレートには `#![forbid(unsafe_code)]` を強制する。

## 結果・トレードオフ

- **利点**:
  - OS ごとの WebView 差異（WebKitGTK と WKWebView の挙動差・依存関係・メモリ制御不能問題）を完全に排除できる。
  - Arena DOM・タイルカリング・タブサスペンド・Pre-request 広告ブロックなど、省メモリに特化したアーキテクチャをエンジン内部まで一貫設計できる。
  - Linux / macOS / 将来 Windows で完全に同一のレンダリング結果とコードベースを維持できる。
- **欠点・リスク**:
  - 複雑な現代 SPA や最新 CSS 仕様すべてへの追従は長期戦となる。
  - **緩和策**: [01-requirements.md](../01-requirements.md) で互換性ティア（Tier 1→2→3）を明確化し、日常の閲覧・調査で最も頻度の高い静的/SSR サイトとフォームから確実に実用化する。
