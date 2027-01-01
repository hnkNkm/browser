# ADR-0009: macOS `<video>`/`<audio>` 再生を AVFoundation + メインスレッドサービスで実現する

- **ステータス**: Accepted
- **日付**: 2027-01-01
- **関連**: [ADR-0008](./0008-macos-window-color-space.md), `docs/02-architecture.md`, `docs/08-platform-and-build.md`, `docs/09-roadmap-and-testing.md` §6.12

## コンテキスト

Phase 1 の汎用メディア再生（`<video>`/`<audio>`）を macOS で実装する。現状は `bootstrap.js` の JS スタブのみで、`canPlayType()` は常に `""`、`play()` は `NotSupportedError`、`src`/`<source>`/`poster` は取得されず、`video` は置換要素でも描画対象でもなかった。QuickJS は JS エンジンとして維持し、YouTube の MSE/SABR 再生は Phase 2 として切り離す（`MediaSource`/`SourceBuffer` は実装も偽装もしない）。

制約:

- AVFoundation の `AVPlayer`/`AVPlayerItem`/`AVPlayerLayer` と AppKit のレイヤー操作はメインスレッド必須。一方、タブエンジンは `TabWorker` ごとの別 OS スレッドで動く。
- エンジン/プラットフォームの DAG を逆流させない: `browser-common` は OS/エンジン非依存、`browser-platform` に `cfg(target_os = "macos")` と FFI を閉じ込む、`browser-js` はエンジン非依存。
- `browser-platform` は `#![deny(unsafe_code)]`、他ライブラリは `#![forbid(unsafe_code)]` を維持する。
- AVFoundation が扱えるのは H.264/AAC の MP4、HLS、MP3 等。WebM/VP9/AV1/Ogg は扱えない。

## 決定

1. **IPC 契約は `browser-common` の plain data**
   - `crates/browser-common/src/media.rs` に `MediaKind`、`MediaCapabilities`（`can_play_type()` / `supports_path()` の純粋関数）、`MediaCommand`（`Load { url, kind, volume, muted, looped, rate }`, `Play`, `Pause`, `Seek { time_ms }`, `SetVolume`, `SetMuted`, `SetLoop`, `SetRate`, `Destroy`）、`MediaEventKind`（`Ready { duration_ms, width, height }`, `Playing`, `TimeUpdate { time_ms }`, `Seeked { time_ms }`, `Ended`, `Error { code, message }`）を追加する。
   - `UiToEngine::MediaEvent { tab_id, media_id, event }`、`EngineToUi::MediaCommand { tab_id, media_id, command }`、`EngineToUi::MediaLayout { tab_id, media_id, rect, visible }` を IPC に追加する。`media_id` は `PageEngine` ごとに単調増加し、ドキュメント遷移でリセットしない（遅延イベントの別ドキュメントへのエイリアスを防ぐ）。

2. **プラットフォームサービス（`browser-platform::media`）**
   - メインスレッド専用の `MediaService` が `AVPlayer`/`AVPlayerItem`/`AVPlayerLayer` を所有する。`MediaService::new()` は `MainThreadMarker` を取得し、非メインスレッドでは `MediaError::NotMainThread` を返す。
   - `attach_window(&window)` は winit の `NSView` にコンテナ `CALayer` を追加し、`AVPlayerLayer`（`videoGravity = ResizeAspect`）をその sublayer にする。コンテナは `masksToBounds = true`、フレームはページ領域（`App::page_rect`）、動画レイヤーのフレームはエンジンが送るページビューポート相対の論理 px 矩形（`MediaLayout`）に一致させる。`CALayer.geometryFlipped` は superlayer 相対なので、コンテナは root layer が flipped でないときだけ flipped にする（`container_geometry_flipped(root_flipped) = !root_flipped`）。winit の flipped `NSView` では root layer も top-left 原点なのでコンテナは非 flipped のままにし、動画レイヤーは常にページ左上原点のフレームで配置する（二重反転による上下鏡像を防ぐ）。root が非 flipped の plain `NSView` では従来どおりコンテナを flipped にし、`container_frame` が bottom-left → top-left の y 変換を行う。`video_layer_geometry_in_window` が CALayer 変換チェーンを通した window 座標（top-left 原点）の実フレームを返す。
   - 可視性: タブがアクティブでない、要素がビューポート外、`readyState < HAVE_METADATA`、エラー時はレイヤーを隠す。`rect_visible_in_page` で部分可視を判定し、部分的なはみ出しはコンテナの `masksToBounds` でページ矩形（クローム下）にクリップする。`set_page_rect`（リサイズ/ズーム/クローム変更）でコンテナと全レイヤーを再配置する。
   - `poll()` はメインスレッドで `AVPlayerItem.status` / `duration` / `presentationSize` / `AVPlayer.currentTime` / `rate` を読み、`Ready`/`Playing`/`TimeUpdate`（約 180 ms スロットル）/`Seeked`/`Ended`/`Error` を返す。`seek` はサンプル精度（tolerance 0）で行い、`currentTime` と要求値が一致する。`looped` は末尾で 0 にシークして継続する。`has_active_media()` はロード中/再生中/シーク中のみ true で、一時停止中はアプリのポーリングを止める。
   - 音声出力は `AVPlayer` が直接行う（macOS では `AVAudioSession` 設定不要）。`<audio>` はレイヤーを持たない。
   - 失敗時は `Error { code: 4, message }`（`MEDIA_ERR_SRC_NOT_SUPPORTED`）を返す。

3. **エンジン（`browser-engine::media` + `PageEngine`）**
   - `PageEngine` が要素ごとの状態（`MediaElementState`: `readyState`, `networkState`, `paused`, `ended`, `seeking`, `currentTime`, `duration`, `volume`, `muted`, `looped`, `playbackRate`, `videoWidth/Height`, `error_code/message`, `current_src`）を所有し、DOM/JS イベントの唯一の権威になる。
   - ソース選択は `src` 属性 → `<source>` 子要素（`type` の `canPlayType` が空ならスキップ、拡張子が WebM/Ogg 等ならスキップ）。`MediaCapabilities::NONE` のビルド/ヘッドレスでは対応ソースがあってもロードせず `error code 4` を返す（偽の成功をしない）。
   - 初期ロードは `navigate_internal` で DOM/画像ロード後に `media_sync_elements()`、JS による動的追加/`src` 変更は `JsHost` が `pending_dynamic_media` に積み、`flush_media()` が `media_sync_dynamic()` → コマンド発行 → DOM イベント配信（最大 8 ラウンド）→ `MediaLayout` 同期を行う。`handle_media_event()` がプラットフォームイベントを状態に反映し、`loadstart`/`durationchange`/`progress`/`loadedmetadata`/`loadeddata`/`canplay`/`canplaythrough`/`play`/`playing`/`pause`/`timeupdate`/`seeking`/`seeked`/`ended`/`error`/`volumechange`/`ratechange`/`emptied` を発火する。
   - `MediaLayout` は `LayoutTree::node_visual_bounds(node, VisualViewport::root(scroll))`（内部スクロール、CSS transform、sticky/fixed の viewport 補正込みの visual コンテント座標）から `(rect - scroll) * zoom` を計算し、ビューポート交差とタブ可視性から `visible` を決める。前回値と異なる場合だけ送る。`visibility: hidden/collapse`、自身または祖先の `opacity: 0` は `media_node_painted` で非表示にする。
   - `media_sync_dynamic` は flush ごとに `!DomTree::is_connected(node)` の media state を破棄して `Destroy` を発行する（SPA の祖先サブツリー削除でも古い AVPlayer / レイヤーを残さない）。`media_sync_elements` も同じ判定を使う。
   - レイアウト: `<video>` は置換要素（既定 300x150、メタデータ到着後は `videoWidth/videoHeight`、CSS 幅のみ指定時は固有アスペクト比を使用）。`poster` は既存の画像パイプラインで描画し、再生前のプレースホルダになる。`<audio>` は UA CSS で `display:none`（Phase 1 は視覚コントロールなし）。`<video controls>` のクリックは再生/一時停止をトグルする（最小限のネイティブ操作）。
   - ナビゲーション/サスペンド/クローズで `media_reset_document()` が全 `media_id` に `Destroy` を送る。エンジンは AVFoundation に一切触れない。

4. **JS バインディング（`browser-js`）**
   - `DomHostBridge` に `media_can_play_type`, `media_property`, `media_play`, `media_pause`, `media_load`, `media_set_current_time`, `media_set_volume`, `media_set_rate` を追加（既定実装は安全側: `""`/`"not_supported"`/`false`）。`JsHost` が `MediaHostRefs` 経由でエンジン状態を読み書きする。子フレームは Phase 1 では `media: None`（メディア要素はルート文書のみ）。
   - `bootstrap.js` の `HTMLMediaElement`/`HTMLVideoElement` を実 API に置換する: `canPlayType`, `load`, `play`（Promise、`playing` で resolve、`error` と `pause()` で reject）, `pause`, `currentTime` get/set, `duration`, `paused`, `ended`, `seeking`, `readyState`, `networkState`, `volume`, `playbackRate`, `muted`/`loop`/`autoplay`/`controls`/`src`/`poster` の属性反映, `videoWidth`/`videoHeight`, `currentSrc`, `error`（`MediaError` クラス、`MEDIA_ERR_*` 定数）, `buffered`/`played`/`seekable`（近似 TimeRanges）, `fastSeek`, `addTextTrack`。`MediaSource`/`SourceBuffer` は定義しない。

5. **依存関係（macOS のみ、exact-pin）**
   - ワークスペース依存に `objc2-av-foundation = "=0.3.2"`（`std`, `AVAnimation`, `AVPlayer`, `AVPlayerItem`, `AVPlayerLayer`, `objc2-quartz-core`, `objc2-core-media`, `objc2-core-foundation`）、`objc2-quartz-core = "=0.3.2"`（`std`, `CALayer`, `objc2-core-foundation`）、`objc2-core-media = "=0.3.2"`（`std`, `CMTime`）、`objc2-core-foundation = "=0.3.2"`（`std`, `CFCGTypes`）を追加する。既存の `objc2` / `objc2-foundation` / `objc2-app-kit` に必要な最小 feature（`objc2-app-kit` の `objc2-quartz-core`, `NSResponder`, `NSGraphics`、`objc2-foundation` の `NSObject`, `NSString`, `NSURL`, `NSError`, `NSDate`, `NSRunLoop`）を追加する。いずれも既に `Cargo.lock` に存在する objc2 ファミリで、新規の外部クレートは追加していない。
   - `crates/browser-platform/Cargo.toml` の `[target.'cfg(target_os = "macos")'.dependencies]` に置き、他 OS のビルドには影響しない。

6. **unsafe の閉じ込め**
   - `browser-platform` は `#![deny(unsafe_code)]` を維持し、`media.rs` の `mod macos` だけにスコープ付き `#[allow(unsafe_code)]` を置く。`attach_window` の raw `NSView` ポインタ参照と、AVFoundation/CoreAnimation の unsafe メソッド呼び出しに `SAFETY:` コメントを付ける。`MediaService` は `MainThreadMarker` を保持して `!Send` になり、メインスレッド外からの使用を型で防ぐ。

## レンダリング経路の選択とトレードオフ

**採用: ネイティブ `AVPlayerLayer` オーバーレイ**（`AVPlayerItemVideoOutput` の CPU フレームコピー経路は不採用）。

- 利点: フレームごとの CPU コピー・IPC 転送・再ラスタライズが不要。AVPlayer が音声と映像をネイティブに同期し、再生は CoreAnimation が進めるためアプリのイベントループが 60fps で回らなくても滑らかに再生される。`AVPlayerLayer.isReadyForDisplay()` とフレーム矩形をテストハーネネスで直接検証できる。
- 欠点: オーバーレイはページ矩形内で常にページ内容より上に描画される。任意の CSS `overflow: hidden`/`transform`/`clip-path`/`opacity`/`z-index` によるクリップや前後関係、`object-fit`（`ResizeAspect` 固定で letterbox は合うが `cover`/`fill` 未対応）、`border`/`padding` の内側への厳密な追従は Phase 1 では不完全。ページスクロール・ズーム・リサイズ・タブ切替・非表示・クローズには追従する。CPU フレーム経路はクリップ/合成の一貫性で優れるが、フレーム転送と毎フレーム再描画のコストが大きいため Phase 2 以降の課題とする。
- ネイティブコントロールバーは持たず、`<video controls>` のクリックで再生/一時停止をトグルするのみ。`<audio controls>` の視覚 UI はない。

## 結果・制限

- **対応**: macOS GUI でローカル/リモート（AVFoundation が取得可能な URL）の H.264/AAC MP4、AVFoundation が扱う HLS、MP3 音声。`<video>` の映像表示、`AVPlayer` による音声出力、`poster` 描画、`<source>` 選択、`canPlayType`、状態プロパティ、Promise ベース `play()`、主要メディアイベント、`<video controls>` クリック、スクロール/リサイズ/ズーム/タブ切替/SPA ナビゲーション/クローズ時のオーバーレイ更新と破棄。CSS transform・sticky・fixed は軸平行 visual bounds として追従する。
- **非対応（偽装しない）**: WebM/VP9/AV1/Ogg/Opus（`canPlayType` は `""`、ソース選択でスキップ/エラーコード 4）、DRM（FairPlay 等）、MSE/`MediaSource`/`SourceBuffer`/SABR（Phase 2、YouTube の通常再生は引き続き不可）、HLS の暗号化/DRM、`object-fit: cover/fill`、回転/スキュー transform の厳密なクリップ、祖先 `overflow: hidden` の任意クリップ（ページ矩形クリップと祖先 sticky/fixed の z 順序は近似）、`<audio controls>` UI、子フレーム内のメディア、autoplay ポリシー（自動再生は属性に従い制限なし）。
- **ネットワーク**: メディア取得は AVFoundation が直接行うため、ブラウザのブロッカー/Cookie/CSP/CORS は適用されない。スキームは `file:`/`http:`/`https:` のみ許可。リモート再生は App Transport Security の影響を受ける（HTTPS 推奨）。
- **検証**: `cargo test` のヘッドレス統合テスト（エンジン状態機械/イベント/ソース選択/レイアウト/ポスター/コントロール/破棄/transform・sticky・fixed・ズーム・リサイズ・visibility/opacity・SPA DOM 削除）、`browser-platform` の pure geometry unit test（root flipped/unflipped の container frame/反転/可視判定）と `media_smoke`/`mse_smoke` 例（実 AVFoundation 再生 + 実 NSWindow へのレイヤーアタッチ + `video_layer_geometry_in_window` の window 座標一致 + `ready_for_display` + シーク + 終了）、GUI 実測（実ブラウザプロセスで autoplay/音声/シーク/ループ/イベント/スクロール/ズーム/タブ切替/SPA 置換/遷移破棄）を実施。スクリーンショットは本環境の画面収録権限がなく取得できなかったため、`AVPlayerItemVideoOutput` の 32BGRA フレームと `AVPlayerLayer.isReadyForDisplay()`、および `EngineToUi::MediaLayout` と `MediaService::video_layer_geometry_in_window` の座標一致で検証した。
