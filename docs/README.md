# 軽量ブラウザ 設計ドキュメント

本ディレクトリは、Linux / macOS（将来的に Windows 対応）向けに **Rust でフルスクラッチ実装する軽量・軽快な Web ブラウザ** の設計仕様書一式を格納する。

> [!IMPORTANT]
> 本ドキュメント群は **後続の実装エージェント（または開発者）が迷わず実装に着手・検証できる粒度** で作成されている。各クレートの責務・データ構造・トレイト境界・マイルストーン別完了基準に従い、段階的に実装を進めること。

---

## プロジェクトビジョン

Chromium 系ブラウザのような大規模ランタイム（起動時数百 MB〜数 GB のメモリ消費）を使わずに済む場面——ドキュメント閲覧、調査、ニュース・技術記事・GitHub・Wiki・軽量な Web サービスの日常利用——において、**「速く起動し、メモリを食わず、一般的なブラウザとして普通に使える」** 選択肢を提供する。

### 設計の 5 原則

1. **省メモリファースト（Memory-First）**
   - DOM / Style / Layout はすべてタブ単位の Arena で管理し、非アクティブタブのサスペンド時に O(1) でメモリを丸ごと解放する。
   - 画像デコードキャッシュ・グリフキャッシュ・HTTP キャッシュに厳格なバイト上限（LRU）を設ける。
2. **フルスクラッチ・モジュラーエンジン**
   - HTML5 パーサ、DOM、CSS3 パーサ・カスケード、レイアウトエンジン、ペイント（DisplayList）を Rust ワークスペース内の独立クレートとして自作する。
   - プラットフォーム基盤（ウィンドウ・TLS・画像デコード・フォントシェーピング）のみ実績ある軽量 Rust クレートに委譲する（詳細は [ADR-0001](./adr/0001-full-scratch-rust-engine.md)）。
3. **ネットワーク層からの徹底した軽量化**
   - 組み込みの広告・トラッカーブロッカーを通信前（DNS/TLS 確立前）で評価し、不要な通信・パース・描画・メモリ消費を根本から遮断する。
4. **No-JS ファースト・段階的インタラクティビティ**
   - 初期マイルストーンでは JavaScript 無し（静的 HTML/CSS + フォーム）で高速かつ破綻なく閲覧できる実用性を確立し、その後 `JsEngine` トレイト越しに軽量 JS ランタイムを段階導入する（[ADR-0004](./adr/0004-javascript-strategy.md)）。
5. **安全性と予測可能な劣化（Graceful Degradation）**
   - コアエンジンクレートは `#![forbid(unsafe_code)]` を原則とする。
   - 未実装の CSS/HTML/JS 機能に遭遇してもクラッシュせず、読みやすいフォールバック表示を維持する。

---

## ドキュメント構成（目次）

| ファイル | 概要 |
| --- | --- |
| [01-requirements.md](./01-requirements.md) | 要件定義（機能要件、非機能目標値、対応 OS、実用ターゲットサイト定義、スコープ外） |
| [02-architecture.md](./02-architecture.md) | 全体アーキテクチャ、Cargo Workspace クレート構成、依存グラフ、スレッド・メッセージング設計 |
| [03-rendering-engine.md](./03-rendering-engine.md) | フルスクラッチエンジン詳細設計（HTML5、Arena DOM、CSS3/Cascade、Layout、DisplayList、描画・フォント・画像） |
| [04-network-and-blocker.md](./04-network-and-blocker.md) | ネットワーク層（HTTP/TLS/Cache/Cookie）、組み込み広告・トラッカーブロッカー、ダウンロード管理 |
| [05-js-and-interactivity.md](./05-js-and-interactivity.md) | イベント処理・ヒットテスト・フォーム送信・JavaScript 段階導入アーキテクチャ |
| [06-ui-and-tab-lifecycle.md](./06-ui-and-tab-lifecycle.md) | ミニマル標準 GUI（Chrome 構成・ショートカット・ページ内検索）、非アクティブタブ自動サスペンド設計 |
| [07-storage-and-security.md](./07-storage-and-security.md) | 永続化（SQLite スキーマ・設定ファイル・OS パス規約）、セキュリティ＆プライバシーモデル |
| [08-platform-and-build.md](./08-platform-and-build.md) | Linux / macOS（将来 Windows）プラットフォーム抽象化、Nix flake / Cargo ビルド構成 |
| [09-roadmap-and-testing.md](./09-roadmap-and-testing.md) | Milestone 0〜5 実装ロードマップ、テスト戦略、ベンチマーク基準、実装エージェント向け引き継ぎ規約 |

### Architecture Decision Records (ADR)

| ADR | 決定事項 |
| --- | --- |
| [ADR-0001](./adr/0001-full-scratch-rust-engine.md) | Rust によるフルスクラッチエンジン採用と外部基盤クレートの境界 |
| [ADR-0002](./adr/0002-arena-dom-and-tab-suspend.md) | Arena ベース DOM とタブ単位メモリ解放・自動サスペンド方式 |
| [ADR-0003](./adr/0003-rendering-backend.md) | クロスプラットフォーム描画バックエンド（`winit` + `softbuffer` + `tiny-skia`）の初期選定 |
| [ADR-0004](./adr/0004-javascript-strategy.md) | JavaScript 対応の段階的戦略（No-JS ファースト + プラガブル軽量ランタイム） |
| [ADR-0005](./adr/0005-web-fonts.md) | Web フォント（WOFF1 / WOFF2 / `local()`）対応と上限 |
| [ADR-0006](./adr/0006-web-platform-dom-shadow-cors.md) | Web プラットフォームサブセット（Arena DOM / Shadow DOM / CORS / Cookie / Canvas / 選択） |
| [ADR-0007](./adr/0007-lightweight-web-standards-and-frames.md) | 軽量 Web 標準準拠のフレーミング（frameset / frame / iframe ブラウジングコンテキスト、Accepted / Phase 1〜3 実装済み） |

---

## 実装エージェント向けクイックスタート

実装に着手する際は、以下の順序で設計書を確認すること：

1. [01-requirements.md](./01-requirements.md) と [02-architecture.md](./02-architecture.md) で全体像とクレート分割・依存方向（DAG）を把握する。
2. [08-platform-and-build.md](./08-platform-and-build.md) に従い、`flake.nix` および Cargo Workspace 雛形を構築する（Milestone 0）。
3. [09-roadmap-and-testing.md](./09-roadmap-and-testing.md) のマイルストーン順に、該当する詳細設計書（`03`〜`07`）を参照しながらクレート単位で実装・テストを進める。
4. 設計上の判断を変更する必要がある場合は、`docs/adr/` に新規 ADR を追加して理由を記録する。
