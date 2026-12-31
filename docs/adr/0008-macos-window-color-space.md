# ADR-0008: macOS ウィンドウ色空間を softbuffer の deviceRGB 画像に一致させる

- **ステータス**: Accepted
- **日付**: 2026-12-31
- **関連**: [ADR-0003](./0003-rendering-backend.md), `docs/02-architecture.md`, `docs/09-roadmap-and-testing.md` §6.5

## コンテキスト

macOS の `softbuffer 0.4.8` バックエンド（`src/backends/cg.rs`）は、`present()` のたびにフレームバッファを `CGImage` 化して `CALayer::setContents` に渡す。このとき `CGImage` の色空間は常に `CGColorSpace::new_device_rgb()` で作られる。

一方、`winit` が作成する既定の `NSWindow` の色空間はディスプレイのプロファイル（本環境では `Color LCD`）であり、deviceRGB の `CGImage` と一致しない。そのため CoreAnimation は毎回の `present()` でフレーム全体を ICC 変換する:

- `CA::Render::prepare_image` → `copy_image` → `create_image_by_rendering` → `CGContextDrawImage` → `CGColorTransformConvertUsingCMSConverter` → `vImageConvert_AnyToAny`
- 実 GUI（macOS arm64、ビルトイン Liquid Retina 1710×1112 pt / scale 2、ウィンドウ `--window-size 849x1044` = 1698×2088 physical = 3.55 Mpx、ローカル fixture、隔離 HOME）での計測:
  - `present` p50 **8.70 ms**（単発クリーン実行、別負荷時は 11.28 ms）、`redraw_total` p50 **10.00 ms**（同 13.05 ms）
  - `sample` でメインスレッドの `CGColorTransformConvertUsingCMSConverter` 配下に 1556 サンプル（`vImageConvert_AnyToAny` 1518）を観測
- スタンドアロンの CoreAnimation commit 計測（プロファイル時の参考値）: deviceRGB 画像を既定ウィンドウへ出すと 3420×2088 で 18.00 ms、3840×2160 で 21.02 ms、5120×2880 で 37.42 ms。ウィンドウと画像の色空間を一致させると（deviceRGB 同士または sRGB 同士）0.01–0.02 ms。

このコストはスクロール時のフレーム提示経路で支配的であり、CPU ラスタライズやエンジンのスクロール処理より大きい。

## 決定

1. **ウィンドウ色空間を deviceRGB に一致させる**:
   - `browser-platform::window::match_window_color_space(&window)` を追加する。macOS ではウィンドウの AppKit raw handle（`AppKitWindowHandle::ns_view`）から `NSView::window()` を取得し、`NSWindow::setColorSpace(Some(&NSColorSpace::deviceRGBColorSpace()))` を呼ぶ。
   - メインスレッドでのみ実行する（`objc2::MainThreadMarker::new()` で確認し、非メインスレッドでは `WindowColorSpaceError::NotMainThread` を返す）。`browser-app` の `resumed()` でウィンドウ作成直後（初回 `present()` 前）に呼び、失敗時は `tracing::warn!` を出す。非 macOS では常に `Ok(())` の no-op。
   - `NSView` ポインタの参照は `crates/browser-platform/src/window.rs` の 1 箇所だけに隔離し、`#[allow(unsafe_code)]` と `SAFETY:` コメントを付ける。`browser-platform` のクレート属性は `#![forbid(unsafe_code)]` から `#![deny(unsafe_code)]` に変更し、他のライブラリクレートは `#![forbid(unsafe_code)]` を維持する。
2. **依存関係の追加（exact-pin、macOS のみ）**:
   - ワークスペース依存に `objc2 = "=0.6.5"`（`std`）、`objc2-app-kit = "=0.3.2"`（`std`, `NSColorSpace`, `NSView`, `NSWindow` の最小 feature）、`objc2-foundation = "=0.3.2"`（`std`）、`raw-window-handle = "=0.6.2"`（`std`）を追加する。
   - `crates/browser-platform/Cargo.toml` では `raw-window-handle` を共通依存、`objc2` / `objc2-app-kit` / `objc2-foundation` を `[target.'cfg(target_os = "macos")'.dependencies]` に置く。いずれも `softbuffer` / `winit` が既に推移依存として `Cargo.lock` に含めているバージョンであり、新規クレートの追加はない。
3. **プラットフォーム分離**:
   - `cfg(target_os = "macos")` のコードはすべて `browser-platform` に閉じ込め、`browser-app` はプラットフォーム非依存の関数呼び出しだけを行う。

## 結果・トレードオフ

- **利点**:
  - 実 GUI の `present` p50 は **8.70–11.28 ms → 1.54–2.42 ms**（約 5–6 倍高速化）、`redraw_total` p50 は **10.00–13.05 ms → 2.85–4.52 ms** に短縮された。
  - `sample` 上で ICC 変換（`CGColorTransformConvertUsingCMSConverter` / `vImageConvert_AnyToAny`）は完全に消えた（after の 3 秒サンプルで 0 サンプル）。残る `present` コストは `CA::Render::copy_image` → `create_image_by_copying` → `CGBlt_copyBytes` による 14.2 MB フレームの共有メモリへのコピー（約 1.3–1.5 ms）で、これは softbuffer が毎回ヒープ上の新しい `Vec<u32>` を `CGDataProvider` に渡す設計に由来する。
  - 非 macOS ビルドには実行時・コード上の影響がない。
- **欠点・リスク**:
  - **カラーマネジメントのトレードオフ**: ウィンドウを deviceRGB にしたため、フレームはディスプレイプロファイル（`Color LCD` 等）へ ICC 変換されなくなる。softbuffer の画像と同じ deviceRGB として解釈されるため表示は一貫するが、sRGB として書かれた web コンテンツの色は色管理された表示とわずかにずれる可能性がある（アンマネージド表示に近い挙動）。将来 sRGB で完全に管理するには、softbuffer の `CGImage` を sRGB にする（上流変更またはカスタムプレゼンタ）か、sRGB ウィンドウ + sRGB 画像の組み合わせへ移行する必要がある。
  - 残る `CA::Render::copy_image` のコピーは softbuffer の公開 API では回避できない。IOSurface / 共有メモリ backed のカスタムプレゼンタへ置き換えれば、色空間一致に加えてこのコピーも削減できる。
  - `NSWindow` の色空間設定は AppKit のメインスレッド API であり、raw handle の `NSView` 参照に 1 箇所の unsafe が必要。メインスレッド確認と生存期間のコメントで局所化している。
