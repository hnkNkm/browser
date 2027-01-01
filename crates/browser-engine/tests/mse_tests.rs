#![cfg(feature = "js-engine")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::media::{MediaCommand, MediaEventKind, MseStreamKind};
use browser_common::{
    EngineToUi, MediaCapabilities, Modifiers, MouseButton, NodeId, Size, TabId, UiToEngine,
};
use browser_engine::{EngineConfig, PageEngine};
use browser_storage::{Config, JsMode};
use support::{TestResponse, TestServer, fixture_path, make_net, node_center};

fn tab() -> TabId {
    TabId(1)
}

fn mse_engine() -> PageEngine {
    let mut config = Config::default();
    config.javascript.mode = JsMode::Enabled;
    let net = make_net(&config);
    let cfg = EngineConfig::from_config(config)
        .with_viewport(Size::new(1024.0, 728.0))
        .with_media_capabilities(MediaCapabilities::AVFOUNDATION);
    PageEngine::new(tab(), cfg, net, None)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).unwrap()
}

fn text_of(engine: &PageEngine, id: &str) -> String {
    let node = engine.dom().get_element_by_id(id).unwrap();
    engine.dom().text_content(node)
}

fn click_node(engine: &mut PageEngine, node: NodeId) -> Vec<EngineToUi> {
    let (x, y) = node_center(engine, node);
    let mut events = engine.handle_command(UiToEngine::PointerDown {
        tab_id: tab(),
        x,
        y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    });
    events.extend(engine.handle_command(UiToEngine::PointerUp {
        tab_id: tab(),
        x,
        y,
        button: MouseButton::Left,
        modifiers: Modifiers::NONE,
    }));
    events
}

fn mse_commands(events: &[EngineToUi]) -> Vec<(u64, MediaCommand)> {
    events
        .iter()
        .filter_map(|event| match event {
            EngineToUi::MediaCommand {
                media_id, command, ..
            } => Some((*media_id, command.clone())),
            _ => None,
        })
        .collect()
}

fn drive_ticks(engine: &mut PageEngine, base: u64, ticks: u32) -> Vec<EngineToUi> {
    let mut events = Vec::new();
    for i in 0..ticks {
        events.extend(engine.tick(base + u64::from(i) * 16));
    }
    events
}

fn media_event(engine: &mut PageEngine, media_id: u64, event: MediaEventKind) -> Vec<EngineToUi> {
    engine.handle_command(UiToEngine::MediaEvent {
        tab_id: tab(),
        media_id,
        event,
    })
}

#[test]
fn mse_api_is_type_supported_and_source_lifecycle() {
    let html = r#"<!doctype html><body>
<video id="v" muted></video><pre id="cap"></pre>
<button id="end">end</button><button id="detach">detach</button>
<script>
const cap = document.getElementById('cap');
const v = document.getElementById('v');
const out = [];
const ev = [];
const T = MediaSource.isTypeSupported;
out.push(typeof MediaSource, typeof SourceBuffer);
out.push(T('video/mp4; codecs="avc1.42E01E"'), T('video/mp4; codecs="avc3.640028"'),
  T('audio/mp4; codecs="mp4a.40.2"'), T('video/mp4; codecs="avc1.42E01E, mp4a.40.2"'),
  T('video/webm; codecs="vp9"'), T('video/mp4; codecs="av01.0.04M.08"'),
  T('audio/mp4; codecs="opus"'), T('video/mp4'));
const ms = new MediaSource();
out.push('init:' + ms.readyState + ':' + isNaN(ms.duration) + ':' + ms.sourceBuffers.length + ':' + ms.activeSourceBuffers.length);
function report(tag) {
  cap.textContent = tag + '|' + out.join(',') + '|' + ev.join('+') + '|' + ms.readyState + '|' +
    (isNaN(ms.duration) ? 'NaN' : ms.duration) + '|' + ms.sourceBuffers.length + '|' +
    ms.activeSourceBuffers.length + '|' + v.src.startsWith('blob:') + '|' +
    v.currentSrc.startsWith('blob:');
}
ms.addEventListener('sourceopen', function () {
  ev.push('sourceopen');
  ms.duration = 1.5;
  const sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
  window.__sb = sb;
  ev.push('sb:' + (sb instanceof SourceBuffer) + ':' + sb.updating + ':' + sb.mode + ':' + sb.buffered.length);
  let bad1 = 'none', bad2 = 'none', bad3 = 'none', bad4 = 'none', bad5 = 'none';
  try { ms.addSourceBuffer('video/webm; codecs="vp9"'); } catch (e) { bad1 = e.name; }
  try { ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"'); } catch (e) { bad2 = e.name; }
  try { ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E, mp4a.40.2"'); } catch (e) { bad3 = e.name; }
  try { sb.appendBuffer('not bytes'); } catch (e) { bad4 = e.name; }
  try { sb.changeType('video/mp4; codecs="av01.0.04M.08"'); } catch (e) { bad5 = e.name; }
  ev.push('bad:' + bad1 + ',' + bad2 + ',' + bad3 + ',' + bad4 + ',' + bad5);
  report('open');
});
ms.addEventListener('sourceended', function () { ev.push('sourceended'); report('ended'); });
ms.addEventListener('sourceclose', function () { ev.push('sourceclose'); report('closed'); });
const url = URL.createObjectURL(ms);
v.src = url;
document.getElementById('end').onclick = function () { ms.endOfStream(); };
document.getElementById('detach').onclick = function () { v.removeAttribute('src'); v.load(); };
</script></body>"#;
    let server = TestServer::start(move |_| TestResponse::html(html));
    let mut engine = mse_engine();
    let mut events = engine.navigate(server.url("/"), None);
    events.extend(drive_ticks(&mut engine, 1_000_000, 5));
    let cap = text_of(&engine, "cap");
    assert!(
        cap.starts_with(
            "open|function,function,true,true,true,true,false,false,false,false,init:closed:true:0:0|sourceopen+sb:true:false:segments:0+bad:NotSupportedError,NotSupportedError,NotSupportedError,TypeError,NotSupportedError|open|1.5|1|1|true|true"
        ),
        "MSE API state: {cap}"
    );
    let commands = mse_commands(&events);
    assert!(
        commands
            .iter()
            .any(|(_, command)| matches!(command, MediaCommand::MseLoad { .. })),
        "expected MseLoad command: {commands:?}"
    );
    assert!(
        !commands
            .iter()
            .any(|(_, command)| matches!(command, MediaCommand::Load { .. })),
        "blob URL must attach MSE, not direct AVPlayer load: {commands:?}"
    );
    let media_id = commands
        .iter()
        .find_map(|(id, command)| matches!(command, MediaCommand::MseLoad { .. }).then_some(*id))
        .unwrap();

    // endOfStream transitions readyState to ended and fires sourceended.
    let end_btn = engine.dom().get_element_by_id("end").unwrap();
    let mut end_events = click_node(&mut engine, end_btn);
    end_events.extend(drive_ticks(&mut engine, 1_000_100, 3));
    let cap = text_of(&engine, "cap");
    assert!(
        cap.starts_with("ended|") && cap.contains("+sourceended|ended|1.5|1|1|true|true"),
        "endOfStream state: {cap}"
    );
    assert!(
        mse_commands(&end_events)
            .iter()
            .any(|(id, command)| *id == media_id && matches!(command, MediaCommand::MseEnd { .. })),
        "expected MseEnd command"
    );

    // Removing src detaches the MediaSource and fires sourceclose.
    let detach_btn = engine.dom().get_element_by_id("detach").unwrap();
    let mut detach_events = click_node(&mut engine, detach_btn);
    detach_events.extend(drive_ticks(&mut engine, 1_000_200, 3));
    let cap = text_of(&engine, "cap");
    assert!(
        cap.starts_with("closed|") && cap.contains("+sourceclose|closed|NaN|0|0|false|false"),
        "detach state: {cap}"
    );
    let detach_commands = mse_commands(&detach_events);
    assert!(
        detach_commands
            .iter()
            .any(|(id, command)| *id == media_id && matches!(command, MediaCommand::Destroy)),
        "detach must destroy the MSE player: {detach_commands:?}"
    );
}

#[test]
fn mse_muxed_append_split_endofstream_and_media_state() {
    let init_hex = hex(&fixture("mse_muxed_init.mp4"));
    let seg0_hex = hex(&fixture("mse_muxed_seg0.m4s"));
    let seg1_hex = hex(&fixture("mse_muxed_seg1.m4s"));
    let html = format!(
        r#"<!doctype html><body>
<video id="v" muted></video><pre id="cap"></pre>
<button id="play">play</button><button id="seek">seek</button>
<script>
function hexToBytes(h) {{
  const out = new Uint8Array(h.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(h.substr(i * 2, 2), 16);
  return out;
}}
const init = hexToBytes('{init_hex}');
const seg0 = hexToBytes('{seg0_hex}');
const seg1 = hexToBytes('{seg1_hex}');
const v = document.getElementById('v');
const cap = document.getElementById('cap');
const events = [];
['loadstart','loadedmetadata','durationchange','canplay','play','playing','pause','timeupdate','seeking','seeked','ended','error'].forEach(function (name) {{
  v.addEventListener(name, function () {{ events.push(name); report(name); }});
}});
const parts = [];
function split(data, sizes) {{
  let off = 0;
  for (let i = 0; i < sizes.length && off < data.length; i++) {{
    const end = Math.min(data.length, off + sizes[i]);
    parts.push(data.subarray(off, end));
    off = end;
  }}
  if (off < data.length) parts.push(data.subarray(off));
}}
split(init, [7, 1, 13]);
split(seg0, [1, 50, 333]);
split(seg1, [13, 100]);
const ms = new MediaSource();
const url = URL.createObjectURL(ms);
let sb = null, idx = 0, updateends = 0, busy = 'none', ended = false;
function report(tag) {{
  cap.textContent = tag + '|' + events.join('+') + '|' + idx + '|' + updateends + '|' +
    ms.readyState + '|' + (sb ? sb.updating : 'nosb') + '|' +
    (sb && sb.buffered.length ? sb.buffered.start(0).toFixed(3) + '-' + sb.buffered.end(0).toFixed(3) : 'none') + '|' +
    (isNaN(ms.duration) ? 'NaN' : ms.duration.toFixed(3)) + '|' + v.duration.toFixed(3) + '|' +
    v.currentTime.toFixed(3) + '|' + v.paused + '|' + v.ended + '|' + v.readyState + '|' +
    v.videoWidth + 'x' + v.videoHeight + '|' + busy + '|' + ms.sourceBuffers.length + '|' +
    ms.activeSourceBuffers.length + '|' + v.buffered.length + ':' +
    (v.buffered.length ? v.buffered.end(0).toFixed(3) : 'none');
}}
function appendNext() {{
  if (idx < parts.length) {{
    const was = sb.updating;
    sb.appendBuffer(parts[idx]);
    if (idx === 0) {{
      try {{ sb.appendBuffer(parts[0]); }} catch (e) {{ busy = e.name; }}
    }}
    events.push('append' + idx + ':' + was + '->' + sb.updating);
    idx++;
    report('appending');
  }} else if (!ended) {{
    ended = true;
    ms.endOfStream();
    events.push('endOfStream');
    report('eos');
  }}
}}
ms.addEventListener('sourceopen', function () {{
  events.push('sourceopen');
  ms.duration = 1.0;
  sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E, mp4a.40.2"');
  sb.addEventListener('updateend', function () {{
    updateends++;
    events.push('updateend' + updateends + ':' + sb.updating);
    appendNext();
  }});
  sb.addEventListener('error', function () {{ events.push('sberror'); }});
  sb.addEventListener('abort', function () {{ events.push('sbabort'); }});
  report('open');
  appendNext();
}});
ms.addEventListener('sourceended', function () {{ events.push('sourceended'); report('sourceended'); }});
v.src = url;
document.getElementById('play').onclick = function () {{
  v.play().then(function () {{ events.push('playresolved'); report('playresolved'); }},
    function (e) {{ events.push('playrej:' + e.name); report('playrej'); }});
}};
document.getElementById('seek').onclick = function () {{ v.currentTime = 0.6; report('seekclick'); }};
</script></body>"#
    );
    let server = TestServer::start(move |_| TestResponse::html(html.clone()));
    let mut engine = mse_engine();
    let mut events = engine.navigate(server.url("/"), None);
    events.extend(drive_ticks(&mut engine, 1_000_000, 60));
    let cap = text_of(&engine, "cap");
    assert!(
        cap.starts_with("sourceended|")
            && cap.contains("updateend11:false")
            && cap.contains("|11|11|ended|false|0.000-1.002|1.000|1.000|")
            && cap.contains("|InvalidStateError|1|1|1:1.002"),
        "muxed append state: {cap}"
    );
    // Setting MediaSource.duration while the media element duration is NaN
    // must propagate a finite duration and fire durationchange.
    assert!(
        cap.contains("durationchange") && cap.contains("|1.000|1.000|0.000|"),
        "MediaSource.duration sync: {cap}"
    );
    assert!(
        cap.contains("append0:false->true")
            && cap.contains("append1:false->true")
            && !cap.contains("sberror"),
        "append/updateend ordering: {cap}"
    );

    let commands = mse_commands(&events);
    let init_bytes = fixture("mse_muxed_init.mp4");
    let seg0_bytes = fixture("mse_muxed_seg0.m4s");
    let seg1_bytes = fixture("mse_muxed_seg1.m4s");
    let media_id = commands
        .iter()
        .find_map(|(id, command)| matches!(command, MediaCommand::MseLoad { .. }).then_some(*id))
        .expect("MseLoad command");
    let mse_init = commands
        .iter()
        .find_map(|(_, command)| match command {
            MediaCommand::MseInit {
                stream,
                data,
                has_video,
                has_audio,
                codecs,
            } => Some((
                *stream,
                data.clone(),
                *has_video,
                *has_audio,
                codecs.clone(),
            )),
            _ => None,
        })
        .expect("MseInit command");
    assert_eq!(mse_init.0, MseStreamKind::Muxed);
    assert_eq!(mse_init.1, init_bytes);
    assert!(mse_init.2 && mse_init.3);
    assert!(mse_init.4.contains("avc1"), "codecs: {}", mse_init.4);
    let appends: Vec<(u64, u64, Vec<u8>)> = commands
        .iter()
        .filter_map(|(_, command)| match command {
            MediaCommand::MseAppend {
                stream,
                data,
                start_ms,
                duration_ms,
            } => Some((*stream, *start_ms, *duration_ms, data.clone())).map(
                |(stream, start, duration, data)| {
                    let _ = stream;
                    (start, duration, data)
                },
            ),
            _ => None,
        })
        .collect();
    assert_eq!(appends.len(), 2, "two muxed segments: {appends:?}");
    assert_eq!(appends[0].0, 0);
    assert!((appends[0].1 as i64 - 500).abs() <= 2);
    assert_eq!(appends[0].2, seg0_bytes);
    assert_eq!(appends[1].0, 500);
    assert!((appends[1].1 as i64 - 502).abs() <= 2);
    assert_eq!(appends[1].2, seg1_bytes);
    assert!(
        commands
            .iter()
            .any(|(id, command)| *id == media_id && matches!(command, MediaCommand::MseEnd { .. })),
        "MseEnd command"
    );

    // play() through the existing media state machine.
    let play_btn = engine.dom().get_element_by_id("play").unwrap();
    let mut play_events = click_node(&mut engine, play_btn);
    play_events.extend(drive_ticks(&mut engine, 1_000_100, 3));
    assert!(
        mse_commands(&play_events)
            .iter()
            .any(|(id, command)| *id == media_id && matches!(command, MediaCommand::Play)),
        "play() must send Play"
    );
    let mut platform_events = media_event(
        &mut engine,
        media_id,
        MediaEventKind::Ready {
            duration_ms: 1019,
            width: 640,
            height: 360,
        },
    );
    platform_events.extend(media_event(&mut engine, media_id, MediaEventKind::Playing));
    platform_events.extend(drive_ticks(&mut engine, 1_000_200, 5));
    let cap = text_of(&engine, "cap");
    assert!(
        cap.contains("playresolved") && cap.contains("|640x360|"),
        "Ready/Playing state: {cap}"
    );
    assert!(
        cap.contains("|1.019|") && cap.contains("canplay"),
        "duration and events: {cap}"
    );
    let _ = platform_events;

    // Seek and Ended update currentTime / ended through the state machine.
    let seek_btn = engine.dom().get_element_by_id("seek").unwrap();
    let mut seek_events = click_node(&mut engine, seek_btn);
    assert!(
        mse_commands(&seek_events)
            .iter()
            .any(|(id, command)| *id == media_id
                && matches!(command, MediaCommand::Seek { time_ms: 600 })),
        "seek sends Seek 600"
    );
    seek_events.extend(media_event(
        &mut engine,
        media_id,
        MediaEventKind::Seeked { time_ms: 600 },
    ));
    seek_events.extend(media_event(
        &mut engine,
        media_id,
        MediaEventKind::TimeUpdate { time_ms: 900 },
    ));
    seek_events.extend(media_event(&mut engine, media_id, MediaEventKind::Ended));
    seek_events.extend(drive_ticks(&mut engine, 1_000_300, 5));
    let cap = text_of(&engine, "cap");
    assert!(
        cap.contains("ended|") && cap.contains("|1.000|1.019|1.019|true|true|4|640x360|"),
        "Ended state: {cap}"
    );
    assert!(
        cap.contains("seeked") && cap.contains("timeupdate"),
        "seek/ended events: {cap}"
    );

    // Closing the tab destroys the MSE player and releases streams.
    let close_events = engine.handle_command(UiToEngine::CloseTab { tab_id: tab() });
    assert!(
        mse_commands(&close_events)
            .iter()
            .any(|(id, command)| *id == media_id && matches!(command, MediaCommand::Destroy)),
        "CloseTab must Destroy the MSE player"
    );
}

#[test]
fn mse_separate_video_audio_source_buffers() {
    let v_init = hex(&fixture("mse_video_init.mp4"));
    let v_seg0 = hex(&fixture("mse_video_seg0.m4s"));
    let v_seg1 = hex(&fixture("mse_video_seg1.m4s"));
    let a_init = hex(&fixture("mse_audio_init.mp4"));
    let a_seg0 = hex(&fixture("mse_audio_seg0.m4s"));
    let a_seg1 = hex(&fixture("mse_audio_seg1.m4s"));
    let html = format!(
        r#"<!doctype html><body>
<video id="v" muted></video><pre id="cap"></pre>
<script>
function hexToBytes(h) {{
  const out = new Uint8Array(h.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(h.substr(i * 2, 2), 16);
  return out;
}}
function concat(a, b) {{
  const out = new Uint8Array(a.length + b.length);
  out.set(a, 0);
  out.set(b, a.length);
  return out;
}}
const vInit = hexToBytes('{v_init}'), vSeg0 = hexToBytes('{v_seg0}'), vSeg1 = hexToBytes('{v_seg1}');
const aInit = hexToBytes('{a_init}'), aSeg0 = hexToBytes('{a_seg0}'), aSeg1 = hexToBytes('{a_seg1}');
const v = document.getElementById('v');
const cap = document.getElementById('cap');
const events = [];
let sbV = null, sbA = null, vStage = 0, aStage = 0, doneV = false, doneA = false, eos = false;
function report(tag) {{
  cap.textContent = tag + '|' + events.join('+') + '|' + ms.readyState + '|' + ms.sourceBuffers.length + '|' +
    ms.activeSourceBuffers.length + '|' + (sbV && sbV.buffered.length ? sbV.buffered.end(0).toFixed(3) : 'none') + '|' +
    (sbA && sbA.buffered.length ? sbA.buffered.end(0).toFixed(3) : 'none') + '|' +
    (isNaN(ms.duration) ? 'NaN' : ms.duration.toFixed(3));
}}
const ms = new MediaSource();
function maybeEnd() {{
  if (doneV && doneA && !eos) {{
    eos = true;
    ms.endOfStream();
    events.push('eos');
    report('eos');
  }}
}}
ms.addEventListener('sourceopen', function () {{
  events.push('sourceopen');
  sbV = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
  sbA = ms.addSourceBuffer('audio/mp4; codecs="mp4a.40.2"');
  events.push('sbs:' + ms.sourceBuffers.length + ':' + ms.activeSourceBuffers.length);
  sbV.appendBuffer(concat(vInit, vSeg0));
  sbA.appendBuffer(concat(aInit, aSeg0));
  sbV.addEventListener('updateend', function () {{
    events.push('vue' + vStage + ':' + sbV.updating);
    if (vStage === 0) {{ vStage = 1; sbV.appendBuffer(vSeg1); }}
    else {{ doneV = true; maybeEnd(); report('vdone'); }}
  }});
  sbA.addEventListener('updateend', function () {{
    events.push('aue' + aStage + ':' + sbA.updating);
    if (aStage === 0) {{ aStage = 1; sbA.appendBuffer(aSeg1); }}
    else {{ doneA = true; maybeEnd(); report('adone'); }}
  }});
  report('open');
}});
ms.addEventListener('sourceended', function () {{ events.push('sourceended'); report('ended'); }});
v.src = URL.createObjectURL(ms);
</script></body>"#
    );
    let server = TestServer::start(move |_| TestResponse::html(html.clone()));
    let mut engine = mse_engine();
    let mut events = engine.navigate(server.url("/"), None);
    events.extend(drive_ticks(&mut engine, 1_000_000, 40));
    let cap = text_of(&engine, "cap");
    assert!(
        cap.starts_with("ended|")
            && cap.contains("sourceopen+sbs:2:2")
            && cap.contains("vue0:false")
            && cap.contains("aue0:false")
            && cap.contains("sourceended")
            && cap.contains("|ended|2|2|1.002|1.114|1.114"),
        "separate SourceBuffer state: {cap}"
    );

    let commands = mse_commands(&events);
    let inits: Vec<(MseStreamKind, bool, bool)> = commands
        .iter()
        .filter_map(|(_, command)| match command {
            MediaCommand::MseInit {
                stream,
                has_video,
                has_audio,
                ..
            } => Some((*stream, *has_video, *has_audio)),
            _ => None,
        })
        .collect();
    assert_eq!(
        inits,
        vec![
            (MseStreamKind::Video, true, false),
            (MseStreamKind::Audio, false, true)
        ]
    );
    let append_streams: Vec<MseStreamKind> = commands
        .iter()
        .filter_map(|(_, command)| match command {
            MediaCommand::MseAppend { stream, .. } => Some(*stream),
            _ => None,
        })
        .collect();
    assert_eq!(
        append_streams,
        vec![
            MseStreamKind::Video,
            MseStreamKind::Audio,
            MseStreamKind::Video,
            MseStreamKind::Audio
        ]
    );
    assert!(
        commands
            .iter()
            .any(|(_, command)| matches!(command, MediaCommand::MseEnd { .. })),
        "MseEnd command"
    );
}

#[test]
fn mse_sequence_remove_changetype_abort_and_parse_error() {
    let init = hex(&fixture("mse_video_init.mp4"));
    let seg0 = hex(&fixture("mse_video_seg0.m4s"));
    let seg1 = hex(&fixture("mse_video_seg1.m4s"));
    let html = format!(
        r#"<!doctype html><body>
<video id="v" muted></video><pre id="cap"></pre>
<script>
function hexToBytes(h) {{
  const out = new Uint8Array(h.length / 2);
  for (let i = 0; i < out.length; i++) out[i] = parseInt(h.substr(i * 2, 2), 16);
  return out;
}}
const vInit = hexToBytes('{init}'), vSeg0 = hexToBytes('{seg0}'), vSeg1 = hexToBytes('{seg1}');
const v = document.getElementById('v');
const cap = document.getElementById('cap');
const ev = [];
let sb = null, stage = 0;
const ms = new MediaSource();
function report(tag) {{
  cap.textContent = tag + '|' + ev.join('+') + '|' + ms.readyState + '|' + (sb ? sb.updating : 'nosb') + '|' +
    (sb && sb.buffered.length ? sb.buffered.length + ':' + sb.buffered.start(0).toFixed(3) + '-' + sb.buffered.end(0).toFixed(3) : '0') + '|' +
    (sb ? sb.mode : '') + '|' + (sb ? sb.type : '') + '|' + (v.error ? v.error.code : 0);
}}
function step() {{
  if (stage === 0) {{ stage = 1; sb.appendBuffer(vInit); }}
  else if (stage === 1) {{ stage = 2; sb.appendBuffer(vSeg0);   }} else if (stage === 2) {{
    stage = 3;
    sb.mode = 'sequence';
    ev.push('mode:' + sb.mode);
    sb.timestampOffset = 0.25;
    ev.push('toff:' + sb.timestampOffset);
    sb.timestampOffset = 0;
    sb.appendWindowStart = 0;
    sb.appendWindowEnd = Infinity;
    ev.push('win:' + sb.appendWindowStart + ':' + sb.appendWindowEnd);
    sb.appendBuffer(vSeg0);
    report('seq');
  }} else if (stage === 3) {{
    stage = 4;
    sb.changeType('video/mp4; codecs="avc3.640028"');
    ev.push('type:' + sb.type);
    sb.remove(0, 0.25);
    report('remove');
  }} else if (stage === 4) {{
    stage = 5;
    sb.appendBuffer(vSeg1);
    ev.push('upd:' + sb.updating);
    sb.abort();
    ev.push('afterabort:' + sb.updating);
    report('abort');
  }} else if (stage === 5) {{
    stage = 6;
    sb.appendBuffer(new Uint8Array([0, 0, 0, 4, 109, 111, 111, 102, 0, 0]));
    report('garbage');
  }} else if (stage === 6) {{
    stage = 7;
    sb.remove(0, Infinity);
    ev.push('removeall');
  }} else if (stage === 7) {{
    stage = 8;
    ms.endOfStream('decode');
    ev.push('eoserr');
  }} else {{
    report('done');
  }}
}}
ms.addEventListener('sourceopen', function () {{
  ev.push('open');
  sb = ms.addSourceBuffer('video/mp4; codecs="avc1.42E01E"');
  sb.addEventListener('updateend', function () {{ ev.push('ue'); step(); }});
  sb.addEventListener('error', function () {{ ev.push('sberror'); }});
  sb.addEventListener('abort', function () {{ ev.push('sbabort'); }});
  step();
}});
ms.addEventListener('sourceended', function () {{ ev.push('sourceended'); report('ended'); }});
v.addEventListener('error', function () {{ ev.push('verror:' + (v.error ? v.error.code : 0)); report('verror'); }});
v.src = URL.createObjectURL(ms);
</script></body>"#
    );
    let server = TestServer::start(move |_| TestResponse::html(html.clone()));
    let mut engine = mse_engine();
    let mut events = engine.navigate(server.url("/"), None);
    events.extend(drive_ticks(&mut engine, 1_000_000, 60));
    let cap = text_of(&engine, "cap");
    assert!(
        cap.starts_with("ended|")
            && cap.contains("verror:3")
            && cap.contains("mode:sequence")
            && cap.contains("toff:0.25")
            && cap.contains("win:0:Infinity")
            && cap.contains("type:video/mp4; codecs=\"avc3.640028\"")
            && cap.contains("upd:true")
            && cap.contains("afterabort:false")
            && cap.contains("sbabort")
            && cap.contains("sberror")
            && cap.contains("removeall")
            && cap.contains("eoserr")
            && cap.contains("sourceended")
            && cap.contains("|ended|false|0|sequence|video/mp4; codecs=\"avc3.640028\"|3"),
        "sequence/remove/abort/error state: {cap}"
    );
    let commands = mse_commands(&events);
    let appends: Vec<(u64, u64)> = commands
        .iter()
        .filter_map(|(_, command)| match command {
            MediaCommand::MseAppend {
                start_ms,
                duration_ms,
                ..
            } => Some((*start_ms, *duration_ms)),
            _ => None,
        })
        .collect();
    // init + seg0 (0..500ms) + duplicated seg0 rewritten by sequence mode
    // (500..1000ms); the aborted seg1 and garbage append emit no commands.
    assert_eq!(
        appends,
        vec![(0, 500), (500, 500)],
        "sequence-rewritten appends: {appends:?}"
    );
    assert!(
        commands.iter().any(|(_, command)| matches!(
            command,
            MediaCommand::MseRemove {
                stream: MseStreamKind::Video,
                start_ms: 0,
                end_ms: 250,
            }
        )),
        "remove command: {commands:?}"
    );
    assert!(
        commands.iter().any(|(_, command)| matches!(
            command,
            MediaCommand::MseRemove {
                stream: MseStreamKind::Video,
                start_ms: 0,
                end_ms: u64::MAX,
            }
        )),
        "remove(0, Infinity) command: {commands:?}"
    );
    assert!(
        commands.iter().any(|(_, command)| matches!(
            command,
            MediaCommand::MseEnd { error: Some(error) } if error == "decode"
        )),
        "endOfStream decode error command: {commands:?}"
    );
}
