# ADR-0010: MSE（MediaSource / SourceBuffer）を fMP4 パーサ + ループバック HLS で AVFoundation に接続する

- **ステータス**: Accepted
- **日付**: 2027-01-01
- **関連**: [ADR-0009](./0009-media-playback.md), `docs/02-architecture.md`, `docs/05-js-and-interactivity.md`, `docs/08-platform-and-build.md`, `docs/09-roadmap-and-testing.md` §6.14

## コンテキスト

Phase 2b として、YouTube の通常再生に必要な Media Source Extensions（MSE）の土台を macOS の AVFoundation 上に実装する。Phase 1（ADR-0009）で `<video>`/`<audio>` の直接 URL 再生、H.264/AAC MP4、HLS、音声出力、`AVPlayerLayer` オーバーレイは動作しているが、`MediaSource`/`SourceBuffer` は存在せず、YouTube は SABR で取得した fMP4 を `appendBuffer()` するため MSE が必須である。

制約:

- AVFoundation は H.264/AAC の ISO BMFF（非断片化 MP4、HLS、fMP4）を扱えるが、WebM/VP9/AV1/Opus は扱えない。MSE でも対応外コーデックを偽装しない。
- `AVPlayer`/`AVPlayerItem`/`AVPlayerLayer` はメインスレッド専用（`MediaService` は `MainThreadMarker` を保持する `!Send`）。一方、`MediaSource`/`SourceBuffer` の状態と JS はタブワーカースレッド（QuickJS）にある。
- 既存のクレート DAG を維持する: `browser-common` は OS/エンジン非依存の IPC データ、`browser-engine` は純粋 Rust の MSE 状態・fMP4 パーサ、`browser-platform` に AVFoundation とループバック HTTP サーバーを閉じ込める。`browser-js` は AVFoundation に触れない。
- `browser-platform` は `#![deny(unsafe_code)]` を維持し、`media.rs` の `mod macos` にのみスコープ付き `#[allow(unsafe_code)]` と `SAFETY:` コメントを置く。
- `MediaSource.isTypeSupported()` は実際に再生できるコーデックのみ `true` を返す。`appendBuffer()` は任意のチャンク分割（ボックス境界を跨ぐ分割を含む）を受け付け、QuickJS をブロックせず順序どおり処理する。

## 決定

### 1. データフロー: エンジンで fMP4 を解析し、IPC でセグメントをプラットフォームへ渡す

1. **JS → エンジン**: `SourceBuffer.appendBuffer(data)` は `ArrayBuffer`/TypedArray/`DataView` を `Uint8Array` ビューに正規化し、QuickJS ネイティブ `mseSbAppend` が Rust の `Vec<u8>` にコピーする。JS は即座に `updating = true` を観測でき、実際の解析とプラットフォームへの送出は `PageEngine::flush_media()` のラウンド内で行う。`updateend` は処理完了後に発火する（仕様どおり `updating` はイベント発火前に `false`）。
2. **エンジン (`browser-engine/src/mse.rs`)**:
   - `MseState` が `MediaSource`（readyState/duration/添付メディア/終了エラー/バッファ群）と `SourceBuffer`（MIME、mode、updating、pending op、segments、buffered ranges、timestampOffset、appendWindow、init メタデータ）を所有する。ID は単調増加。
   - `Mp4Parser` が SourceBuffer ごとにストリーミング解析する。不完全なボックスは `pending` に保持し、任意のバイト境界で分割された `appendBuffer()` を再開できる。トップレベルは `ftyp`/`moov`（init）、`styp`/`moof`/`mdat`（media segment）を扱い、`moof` は後続の `mdat` が揃うまで待つ。`sidx`/`free`/`skip`/`emsg`/`prft`/`uuid` は無視する。
   - init 解析: `mvhd`/`mehd` の duration、`trak`/`tkhd` のトラック ID・幅高さ、`mdia`/`mdhd` の timescale、`hdlr` のハンドラ（`vide`/`soun`）、`stsd` のコーデック（`avc1`/`avc3`/`mp4a` のみ許可）、`mvex`/`trex` のデフォルトサンプル duration。init は `ftyp + moov` をプラットフォームへ送る。
   - media fragment 解析: `traf` ごとに `tfhd`（track ID、default sample duration、フラグ）、`tfdt`（version 0/1 の baseMediaDecodeTime）、`trun`（sample duration の合計、default duration フォールバック）を読み、`mdhd` timescale でミリ秒へ変換する。muxed fragment では映像トラックのタイムラインを優先し、音声のみなら音声を使う。
   - `mode = "sequence"` は各フラグメントの `tfdt` を「直前のバッファ末尾」へ書き換える（`tfdt` 値のパッチ）。`timestampOffset` は segments モードで `tfdt` に加算する。`appendWindowStart`/`appendWindowEnd` は完全に窓外のセグメントを破棄する（部分トリムは近似）。
   - `buffered` はセグメントの `[start_ms, start_ms + duration_ms)` をマージした近似 TimeRanges。`remove(start, end)` は重複するセグメント単位で削除し（`end = Infinity` は `u64::MAX` として全削除）、`MseRemove` を送出する。`abort()` は部分ボックス状態を破棄し、updating 中なら `abort` → `updateend` を発火する。`changeType()` は対応 MIME を再検証し、ロール衝突時は `NotSupportedError`。
   - 解析エラーは SourceBuffer の `error` → `updateend` を発火し、部分状態をリセットして以後の append を継続可能にする。
3. **IPC (`browser-common/src/media.rs`)**: `MseStreamKind { Muxed, Video, Audio }` と `MediaCommand::{MseLoad, MseInit, MseAppend, MseEnd, MseRemove}`、`MediaEventKind::DurationChanged { duration_ms }` を追加する。`MediaCommand::MseInit` は `has_video`/`has_audio` と `codecs` を含む。`MseLoad` はメディア要素ごとのエントリ作成のみ行い、`AVPlayerItem` は最初のメディアセグメント到着時に遅延生成する（空の HLS プレイリストを AVPlayer に読ませないため）。
4. **メディア要素との統合**: `video.src = URL.createObjectURL(ms)` の `blob:` URL は `MseState::blob_urls` で MediaSource に解決され、`SourceSelection::MediaSource` として `MediaElementState.mse_source` に紐付く。既存の `HTMLMediaElement` 状態機械（`play`/`pause`/`currentTime`/`duration`/`readyState`/イベント）をそのまま通す。`video.buffered`/`seekable` は添付 MSE がある場合 `mediaProperty("buffered")` の範囲文字列を使う。`MediaSource.duration` 設定や `endOfStream()` は添付メディアの `duration`/`durationchange` に同期する。`endOfStream(error)` の `network`/`decode` は `MediaError` code 2/3 に対応する。

### 2. プラットフォーム: ループバック HTTP の HLS プレイリストで AVFoundation に渡す

`MediaService`（macOS メインスレッド）は、最初の `MseLoad` で `127.0.0.1:0` にバインドする内部 HTTP サーバー `HlsServer` を遅延起動する。`MediaService` の shutdown/ドロップでサーバースレッドを停止する。接続ごとにスレッドを spawn し、AVPlayer が master/audio/video/segment を並列に要求してもブロックしない。`HlsReply` は `Arc<Vec<u8>>` を保持し、セグメント要求でバイト列を複製しない（Range 要求時のみスライスをコピーする）。

- プレイリスト URL: `http://127.0.0.1:<port>/mse/<token>/master.m3u8`（または `muxed.m3u8`/`video.m3u8`/`audio.m3u8`）。セグメントは `/mse/<token>/<stream>/init.mp4` と `/mse/<token>/<stream>/<seq>.m4s`。
- レイアウト:
  - 単一の muxed / video-only / audio-only ストリーム: そのまま media playlist（`#EXT-X-MAP` + `#EXTINF` 列、`#EXT-X-PLAYLIST-TYPE:EVENT`、`#EXT-X-INDEPENDENT-SEGMENTS`、`#EXT-X-TARGETDURATION = ceil(max EXTINF)`）。
  - 別々の video + audio SourceBuffer: `master.m3u8`（`#EXT-X-MEDIA:TYPE=AUDIO` + `#EXT-X-STREAM-INF:BANDWIDTH=12000000,CODECS="avc1...,mp4a...",AUDIO="aud"` + `video.m3u8`）と `video.m3u8`/`audio.m3u8`。両方に有効なセグメントが揃った時点で master を選ぶ。
  - 最初のセグメント到着時に `AVPlayerItem` を生成して `AVPlayer` に装着する。後から別トラックのセグメントが来てレイアウトが変わった場合は、`AVPlayerItem` を作り直して現在時刻を `pending_ready_seek_ms` で復元する（再生開始前のことが多いため実質的にコストなし）。
- `MseEnd` は全プレイリストに `#EXT-X-ENDLIST` を付与する。AVPlayer は EVENT プレイリストを `TARGETDURATION` 周期で再取得し、終端を検出して `Ended` を返す。`MseRemove` はプレイリストから該当セグメントを除く（`#EXT-X-MEDIA-SEQUENCE` は残先頭の seq）。強制リロードは行わず、通常の HLS リロードに任せる。
- 既存の `poll()` を拡張し、`item: Option<AVPlayerItem>` に対応、`DurationChanged` を検出、`Ready` は初回のみ、再ロード時は `announced_ready` を保持して `DurationChanged` のみ通知する。`Seek`/`Play`/`Pause`/`SetVolume`/`SetMuted`/`SetLoop`/`SetRate` は既存の `MediaService` 実装をそのまま使う。
- ループバックは `http://127.0.0.1` で、ATS のローカル例外なしに AVPlayer が取得できることを実測した（Apple の HLS fMP4 例と自作 fMP4 の両方で Ready/Playing/Seek/Ended を確認）。

### 3. JS API (`browser-js`)

- `bootstrap.js` に `MediaSource`/`SourceBuffer` クラス（`EventTarget` 継承）を常に定義する。バックエンドが無いホストでは `new MediaSource()` が `NotSupportedError`、`MediaSource.isTypeSupported()` は `false`、`URL.createObjectURL` は空 URL で失敗する（偽の成功をしない）。
- `MediaSource.isTypeSupported(type)` はホストの `MediaCapabilities::is_mse_type_supported()` を呼ぶ。`video/mp4` の `avc1.*`/`avc3.*`（2–8 桁の 16 進プロファイル/レベル、映像 1 本 + 任意で AAC 1 本）、`audio/mp4` の `mp4a.40.*`（1 本）のみ `true`。WebM/VP9/AV1/Opus/H.264 以外の MP4 コーデック、codecs パラメータなし、未知 MIME は `false`。`avc1.42001E`/`avc1.4D400C`/`avc1.4d401f` などの個別映像 MIME と `mp4a.40.2` の音声 MIME を別々に受理する（YouTube は combined MIME だけでは対応と認識しない）。
- `MediaSource`: `addSourceBuffer`（未対応/ロール重複は `NotSupportedError`、readyState が open でない/closed は `InvalidStateError`）、`removeSourceBuffer`、`endOfStream(error?)`、`duration` get/set（NaN/負値は `TypeError`、closed または updating 中は `InvalidStateError`）、`readyState`、`sourceBuffers`/`activeSourceBuffers`、`sourceopen`/`sourceended`/`sourceclose`（webkit 接頭辞イベントも発火）。
- `URL.createObjectURL(mediaSource)` は `blob:browser-mse/<source>-<seq>` を返し、`revokeObjectURL` でマップを削除する。`video.src = blobUrl` で既存メディア要素に MSE を接続する。
- `SourceBuffer`: `appendBuffer`（ArrayBuffer/TypedArray/DataView、updating 中は `InvalidStateError`、上限超過は `QuotaExceededError`）、`abort`、`remove(start, end)`（`end = Infinity` を許可）、`changeType`、`updating`、`mode`（`segments`/`sequence`）、`buffered`（複数範囲の TimeRanges）、`timestampOffset`、`appendWindowStart`、`appendWindowEnd`、`type`、イベント `updateend`/`error`/`abort`。
- ネイティブ境界: `DomHostBridge` に `mse_*` メソッド、QuickJS に `__native.mse*` 関数、`JsEngine::mse_event(source_id, sb_id, event_type)` と JS フック `__browser_mse_event` を追加。MSE イベントは `PageEngine::flush_media()` の既存メディアイベントラウンドに統合し、JS リスナー内の追加 `appendBuffer`/`play()` を同じ flush サイクル内で再処理する（上限 32 ラウンド、残りは次 tick で処理）。`next_wake_deadline`/`has_pending_js_work` は MSE の未処理作業を考慮する。

### 4. 依存関係・unsafe

- 既存の macOS 専用 objc2 ファミリに追加機能を有効化するのみ: `objc2-foundation` の `NSDictionary`/`NSValue`、`objc2-av-foundation` の `AVPlayerItemOutput`/`AVPlayerItemTrack`/`AVAssetTrack`/`AVMediaFormat`/`objc2-core-video`、`objc2-core-video = "=0.3.2"`（`std`, `CVBase`, `CVBuffer`, `CVImageBuffer`, `CVPixelBuffer`, `CVReturn`）。いずれも既に `Cargo.lock` に存在し、新規外部クレートは追加していない。`browser-platform/Cargo.toml` の macOS target dependency に追加する。
- unsafe は `browser-platform/src/media.rs` の `mod macos` 内のみ（`AVPlayerItemVideoOutput` の生成、`CVPixelBuffer` のロック/行コピー、`AVPlayerItem` の差し替え、`AVAssetTrack.mediaType` 参照）。すべて `SAFETY:` コメントを付け、メインスレッド制約は `MainThreadMarker` で保証する。他のライブラリの `#![forbid(unsafe_code)]` は維持する。

## 代替案とトレードオフ

- **AVAssetResourceLoader カスタムスキーム**: AVPlayer に `browser-mse://` を直接読ませる案。カスタム NSURL スキームで HLS プレイリスト再取得とセグメント範囲要求をさばく必要があり、Objective-C の `AVAssetResourceLoaderDelegate` サブクラス実装とライフタイム管理が複雑になる。ループバック HTTP HLS は純 Rust の小さなサーバーで済み、実際に AVPlayer で muxed/別トラックの両方を検証できたため不採用。
- **成長する fMP4 ファイルを AVPlayerItem に直接読ませる**: AVPlayer は開始時に先頭の長さ/ボックスを一度だけ取得するため、追記された後続フラグメントを認識しない。HLS の EVENT プレイリスト再取得なら追記を認識できるため不採用。
- **サーバー側で別トラックを 1 本の fMP4 に再マルチプレクス**: `moof`/`mdat` の再構成が必要で複雑。HLS master playlist の audio rendition + video stream で AVPlayer が同期再生できることを確認できたため不採用。
- **`MediaSource.isTypeSupported` で H.264/AAC 以外も true**: YouTube は VP9/AV1 を優先するため、偽の true は再生失敗のエラー画面になる。実再生できる H.264/AAC fMP4 のみ true とし、YouTube には H.264/AAC を選択させる。

## 結果・制限

- **対応**: macOS で H.264/AAC の fMP4（`ftyp`/`moov` init + `moof`/`mdat`）を、muxed 単一 SourceBuffer または別々の video + audio SourceBuffer として再生。任意チャンク分割 append、複数 append、`updateend` 順序、`endOfStream`、シーク（buffered 範囲内）、`remove`（セグメント単位、`0..Infinity` 含む）、`abort`、`changeType`、`timestampOffset`、`appendWindowStart/End`（窓外破棄）、`mode=sequence`（tfdt 書換え）、`buffered` TimeRanges、MediaSource の readyState/duration/イベント、blob URL 接続、既存の `HTMLMediaElement` 状態機械・イベント・オーバーレイ。
- **非対応（偽装しない）**: WebM/VP9/AV1/Opus/Ogg（`isTypeSupported` は `false`、`addSourceBuffer` は `NotSupportedError`）、DRM/暗号化、複数 video SourceBuffer や複数 audio SourceBuffer（ロール重複は `NotSupportedError`）、fMP4 内の複数 video/audio トラック、部分的な appendWindow トリム、厳密な `remove` 部分クリップ、HLS の暗号化/DRM、子フレーム内の MSE（メディアはルート文書のみ）、JS 無効時の MSE。
- **既知の近似**: muxed フラグメントのタイムラインは映像トラック基準（音声が映像より長い場合は映像終端で切れる）。先頭フラグメントの `tfdt` が 0 でない場合、HLS の 0 基準タイムラインと MSE の buffered 範囲が一致しない（通常の MSE ストリームは 0 起点）。`remove` 後にプレイリストが空になると AVPlayer は待機/停止することがある。`endOfStream` の `ENDLIST` 反映は AVPlayer の HLS リロード周期（`TARGETDURATION`）に依存する。appendWindow は部分的なセグメントの切り詰めをせず、完全に窓外のセグメントだけを破棄する。
- **検証**: `browser-common` の codec マトリクス、`browser-engine` の統合テスト（API/コードック/チャンク分割/updateend/endOfStream/別トラック/sequence/remove/abort/error）、`browser-platform` の `mse_smoke` 例（実 NSWindow + AVPlayer、muxed/別トラックで Ready/Playing/Seek/Ended、`AVPlayerLayer.isReadyForDisplay`、レイヤー幾何、`AVPlayerItemVideoOutput` 32BGRA 640x360 フレームの非黒画素 229,722/230,400 以上、`AVPlayerItem.tracks` が video+audio）。`docs/09` §6.14 を参照。
