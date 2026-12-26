# ADR-0005: 最小限の Web フォント（`@font-face` / WOFF1 / WOFF2 / `local()`）対応

- **ステータス**: Accepted
- **日付**: 2026-12-26
- **更新**: 2026-12-27（WOFF2 デコード、`local()` エイリアス、エンジン統合を反映）

## コンテキスト

FreeBSD ドキュメントポータル等の実ページは `@font-face` で Inter（本文）と FontAwesome（アイコン）を読み込む。未対応だと本文がフォールバックフォントになり、アイコンは豆腐（欠落グリフ）になる。WOFF2 は Brotli ベースの専用コンテナで `glyf`/`loca`（および `hmtx`）の変換を伴うため、フルスクラッチ方針の下では新規クレート・大規模実装を避けつつ、実サイトで一般的な WOFF2 のみを提供するページも扱えるようにする必要がある。また CSS の `local(...)` ソースはインストール済みフォントを再利用するため、ネットワーク取得なしで `@font-face` を満たせる。

## 決定

1. **WOFF1・WOFF2・生の TTF/OTF を対応対象とする**:
   - WOFF1 は zlib 圧縮された sfnt テーブルを再構築するだけであり、既存ワークスペース依存の `flate2` で実装できる。`browser-gfx::decode_woff1` が検証付きで sfnt バイト列へ展開し、`TextEngine::register_web_font` が `fontdb` に登録して計測・シェーピングキャッシュを無効化する。
   - WOFF2 は純 Rust の `wuff 0.2.10`（MIT、exact-pin、`default-features = false, features = ["brotli"]`）でデコードする。`wuff` は Google の C++ `woff2` の純 Rust 移植で、`glyf`/`loca`/`hmtx` 変換と WOFF2 コレクションに対応し、実コードに `unsafe` を含まない。既存ワークスペースの `brotli-decompressor` と `bytes` を再利用するため、`Cargo.lock` への追加は `wuff` 1 パッケージのみで、Brotli 実装の重複も発生しない。C++/FFI を伴う `woofwoof`/`woff2-sys` や、旧 Brotli を重複して引き込む `woff2 0.3` 系、MSRV が 1.85 を超えるクレートは採用しない。
   - `browser-gfx::decode_woff2(data, max_output_bytes)` は `wOF2` 署名、ファイル長、テーブル数、`totalSfntSize` を検証し、`max_output_bytes`（`memory.web_font_cache_mb` の残予算、デフォルト 8 MiB）を超える場合は `wuff` 呼び出し前に `GfxError::TooLarge` で拒否する。展開後も出力サイズと sfnt マジックを再検証する。`wuff` 自身も 128 MiB の出力上限と 100 倍の圧縮率上限を強制する。
   - 既存の WOFF1 デコーダは維持し、`browser-gfx` から `decode_woff1` と `decode_woff2` を公開する。
   - バイナリ影響: `wuff` は約 2.5k 行の純 Rust デコーダで、Brotli は既存の `browser-net` 経由でリンク済みのため追加は限定的だが、リリースビルドでサイズを確認する。なおインライン SVG の resvg は `text` + `system-fonts` 機能を有効化しており、登録済み Web フォントは resvg に渡さない。単体テスト用に SIL Open Font License 1.1 の Abel Regular WOFF2（Google woff2 圧縮、11,632 バイト）を `crates/browser-gfx/tests/fixtures/Abel.google.woff2` に同梱し、`Abel-OFL.txt` を併記する。
2. **`local()` ソースをインストール済みフォントのエイリアスとして解決する**:
   - `browser-css` は既に `FontFaceSource::Local(String)` を構造化して解析する。
   - `TextEngine::register_local_font(family, local_name)` がシステムフォント DB を遅延初期化し、インストール済みフォントのローカライズ済みファミリ名（name ID 16/1）と PostScript 名（ID 6）を大文字小文字無視で照合し、`@font-face` の `family` を正規のインストール済みファミリ名へエイリアスする。計測・シェーピングキャッシュを無効化し、正規ファミリ名を返す。
   - 制限: フルネーム（name ID 4）は照合しない。`@font-face` の weight/style 記述子は引き続き適用せず、登録フェイスのメトリクスに委ねる。
   - `browser-engine` の `load_document_web_fonts` は `face.sources` を宣言順に走査し、`Local` を URL 取得と組み合わせて試し、失敗時は次のソースへフォールバックする。`web_font_format_supported` は `woff2` を含み、`wOF2` ブランチで `decode_woff2` を呼ぶ。
3. **スタイルシートの基底 URL を保持して収集する**:
   - `browser-css` は `@font-face` の `src` を `url`/`format`/`local` の構造化エントリとして解析する。
   - `browser-engine` は外部 CSS（`@import` 先を含む最終 URL 基準）と `<style>`（文書基底 URL 基準）から `@font-face` を収集し、文書ロード時に最初の対応ソースを `ResourceType::Font` として取得する。CSP・ブロッカー・キャンセル・HTTP キャッシュを既存経路に委ねる。
4. **デフォルト有効・上限付きキャッシュ**:
   - `general.load_web_fonts` のデフォルトを `true` とし、`false` では取得・登録を一切行わない。
   - 登録済み URL はタブ内で再利用し、展開後フォントの合計バイト数を `memory.web_font_cache_mb`（デフォルト 8 MiB）で上限とする。WOFF2 はヘッダの `totalSfntSize` を事前検証して上限超過を展開前に拒否する。

## 結果・トレードオフ

- **利点**: WOFF2 のみを提供するページでも Web フォントを描画でき、WOFF2 の展開は既存の Brotli 依存を再利用する純 Rust 実装で行える。`local()` はネットワーク取得・キャッシュ消費なしでインストール済みフォントを再利用できる。テスト用 WOFF2 フィクスチャは OFL 1.1 の Abel Regular で、ライセンス表示を同梱する。
- **欠点・リスク**: `wuff` は MIT だが公開アーカイブに `LICENSE` ファイルを含まず Cargo メタデータ/README の記載のみ（必要ならリポジトリのライセンス全文を確認・記録する）。WOFF2 のヘッダ `totalSfntSize` が実際の展開サイズより小さい悪意あるフォントでは `wuff` の 128 MiB 上限まで展開してから事後チェックで拒否される（通常の 8 MiB 上限超過はヘッダ事前チェックで拒否）。`local()` はフルネーム（ID 4）と `@font-face` の weight/style 記述子を扱わず、PostScript 名一致時もファミリ単位のエイリアスとなる。文書 CSS と登録済み Web フォントはインライン SVG の resvg には渡さない。
