//! Headless benchmark runners for `--bench-tabs` and `--bench-scroll`.
//!
//! Neither mode touches `winit`, `softbuffer` or any display server. The
//! multi-tab mode spawns one real [`TabWorker`] per tab (one OS thread and one
//! [`PageEngine`] each, matching the GUI tab model) and measures engine-tracked
//! memory after every tab has loaded. The scroll mode drives a single
//! [`PageEngine`] directly with synthetic [`UiToEngine::Scroll`] commands so it
//! can time each scroll frame and inspect the scroll tile telemetry.

use std::fmt::Write as _;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

use browser_common::{EngineToUi, Size, TabId, TabMemoryStats, UiToEngine};
use browser_engine::headless::{self, HeadlessOptions};
use browser_engine::{EngineConfig, TabWorker};
use browser_net::{NetClient, NetConfig};

/// Default input for `--bench-tabs` when no positional input is given.
pub const DEFAULT_BENCH_TABS_INPUT: &str = "crates/browser-engine/tests/fixtures/basic.html";
/// Default input for `--bench-scroll` when no positional input is given.
pub const DEFAULT_BENCH_SCROLL_INPUT: &str = "crates/browser-engine/tests/fixtures/long.html";
/// Per-tab load deadline for `--bench-tabs`.
pub const BENCH_LOAD_TIMEOUT: Duration = Duration::from_secs(15);
/// Vertical scroll delta per synthetic frame in `--bench-scroll`.
pub const BENCH_SCROLL_DELTA_Y: f32 = 96.0;

/// Per-tab outcome of `--bench-tabs`.
#[derive(Debug, Clone)]
pub struct BenchTabResult {
    /// 1-based tab index.
    pub tab: usize,
    /// Engine memory report emitted by the load, when it arrived.
    pub memory: Option<TabMemoryStats>,
    /// Delivered frame `(width, height, bytes)`, when it arrived.
    pub frame: Option<(u32, u32, usize)>,
    /// Failure reason (load failure, timeout, worker exit).
    pub failure: Option<String>,
}

/// Aggregate report for `--bench-tabs`.
#[derive(Debug, Clone)]
pub struct BenchTabsReport {
    /// Resolved input URL shared by every tab.
    pub input_url: String,
    /// Logical viewport used for every tab.
    pub viewport: Size,
    /// Page zoom factor.
    pub zoom: f32,
    /// Per-tab results in tab order.
    pub tabs: Vec<BenchTabResult>,
    /// Failure lines (`tab N: reason`), empty when every tab loaded.
    pub failures: Vec<String>,
}

impl BenchTabsReport {
    /// Sum of the per-tab engine memory reports (saturating).
    pub fn summed_memory(&self) -> TabMemoryStats {
        let mut sum = TabMemoryStats::default();
        for tab in &self.tabs {
            let Some(mem) = &tab.memory else {
                continue;
            };
            sum.dom_bytes = sum.dom_bytes.saturating_add(mem.dom_bytes);
            sum.style_bytes = sum.style_bytes.saturating_add(mem.style_bytes);
            sum.layout_bytes = sum.layout_bytes.saturating_add(mem.layout_bytes);
            sum.display_list_bytes = sum
                .display_list_bytes
                .saturating_add(mem.display_list_bytes);
            sum.image_bytes = sum.image_bytes.saturating_add(mem.image_bytes);
            sum.js_bytes = sum.js_bytes.saturating_add(mem.js_bytes);
            sum.other_bytes = sum.other_bytes.saturating_add(mem.other_bytes);
            sum.frame_count = sum.frame_count.saturating_add(mem.frame_count);
            sum.frame_overhead_bytes = sum
                .frame_overhead_bytes
                .saturating_add(mem.frame_overhead_bytes);
        }
        sum
    }

    /// True when every tab loaded and reported its memory.
    pub fn is_ok(&self) -> bool {
        self.failures.is_empty()
    }

    /// Deterministic text report printed by the CLI.
    pub fn format(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "bench-tabs: tabs={} input={} viewport={:.0}x{:.0} zoom={}",
            self.tabs.len(),
            self.input_url,
            self.viewport.width,
            self.viewport.height,
            self.zoom
        );
        let mut measured = 0usize;
        for tab in &self.tabs {
            if let Some(mem) = &tab.memory {
                measured += 1;
                let frame = match tab.frame {
                    Some((width, height, bytes)) => format!("{width}x{height}:{bytes}"),
                    None => "none".to_string(),
                };
                let _ = writeln!(
                    out,
                    "tab {}: status=ok total_bytes={} dom_bytes={} style_bytes={} layout_bytes={} display_list_bytes={} image_bytes={} js_bytes={} other_bytes={} frame_overhead_bytes={} frame_count={} frame={}",
                    tab.tab,
                    mem.total_bytes(),
                    mem.dom_bytes,
                    mem.style_bytes,
                    mem.layout_bytes,
                    mem.display_list_bytes,
                    mem.image_bytes,
                    mem.js_bytes,
                    mem.other_bytes,
                    mem.frame_overhead_bytes,
                    mem.frame_count,
                    frame
                );
            } else {
                let _ = writeln!(
                    out,
                    "tab {}: status=failed reason={}",
                    tab.tab,
                    tab.failure.as_deref().unwrap_or("unknown")
                );
            }
        }
        let sum = self.summed_memory();
        let average = sum.total_bytes().checked_div(measured).unwrap_or(0);
        let _ = writeln!(
            out,
            "sum: measured_tabs={} total_bytes={} average_total_bytes={} dom_bytes={} style_bytes={} layout_bytes={} display_list_bytes={} image_bytes={} js_bytes={} other_bytes={} frame_overhead_bytes={}",
            measured,
            sum.total_bytes(),
            average,
            sum.dom_bytes,
            sum.style_bytes,
            sum.layout_bytes,
            sum.display_list_bytes,
            sum.image_bytes,
            sum.js_bytes,
            sum.other_bytes,
            sum.frame_overhead_bytes
        );
        let _ = writeln!(out, "failures={}", self.failures.len());
        for (index, failure) in self.failures.iter().enumerate() {
            let _ = writeln!(out, "failure {}: {failure}", index + 1);
        }
        out
    }
}

fn missing_events(load_finished: bool, frame: bool, memory: bool) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !load_finished {
        parts.push("LoadFinished");
    }
    if !frame {
        parts.push("FrameReady");
    }
    if !memory {
        parts.push("MemoryReport");
    }
    parts.join(",")
}

struct TabProgress {
    worker: Option<TabWorker>,
    load_finished: bool,
    frame: Option<(u32, u32, usize)>,
    memory: Option<TabMemoryStats>,
    failure: Option<String>,
}

impl TabProgress {
    fn is_done(&self) -> bool {
        self.failure.is_some()
            || (self.load_finished && self.frame.is_some() && self.memory.is_some())
    }
}

/// Run the multi-tab benchmark with the default per-tab load deadline.
pub fn run_bench_tabs(
    input: Option<&str>,
    count: usize,
    opts: &HeadlessOptions,
) -> Result<BenchTabsReport, String> {
    run_bench_tabs_with_timeout(input, count, opts, BENCH_LOAD_TIMEOUT)
}

/// Run the multi-tab benchmark with an explicit load deadline (tests).
pub fn run_bench_tabs_with_timeout(
    input: Option<&str>,
    count: usize,
    opts: &HeadlessOptions,
    timeout: Duration,
) -> Result<BenchTabsReport, String> {
    if count == 0 {
        return Err("--bench-tabs requires a tab count > 0".to_string());
    }
    let input = input.unwrap_or(DEFAULT_BENCH_TABS_INPUT);
    let url = headless::resolve_input(input)?;
    let mut net_cfg = NetConfig::from_config(&opts.config);
    if !opts.use_disk_cache {
        net_cfg = net_cfg.with_cache_dir(None);
    }
    let net = NetClient::new(net_cfg).map_err(|error| error.to_string())?;
    let engine_cfg = EngineConfig::from_config(opts.config.clone())
        .with_viewport(opts.viewport)
        .with_scale_factor(opts.scale_factor)
        .with_zoom(opts.zoom)
        .with_paint_on_load(true);

    let mut states: Vec<TabProgress> = Vec::with_capacity(count);
    for index in 0..count {
        let tab_id = TabId((index as u64).saturating_add(1));
        let worker = TabWorker::spawn(tab_id, engine_cfg.clone(), net.clone(), None);
        let mut state = TabProgress {
            worker: Some(worker),
            load_finished: false,
            frame: None,
            memory: None,
            failure: None,
        };
        if let Some(worker) = &state.worker
            && worker
                .commands
                .send(UiToEngine::Navigate {
                    tab_id,
                    url: url.clone(),
                    referrer: None,
                })
                .is_err()
        {
            state.failure = Some("worker command channel closed".to_string());
        }
        states.push(state);
    }

    let start = Instant::now();
    let deadline = start.checked_add(timeout);
    loop {
        if deadline.is_none_or(|deadline| Instant::now() >= deadline) {
            break;
        }
        let mut all_done = true;
        for state in &mut states {
            if state.is_done() {
                continue;
            }
            all_done = false;
            let Some(worker) = &state.worker else {
                state.failure = Some("worker missing".to_string());
                continue;
            };
            loop {
                match worker.events.try_recv() {
                    Ok(EngineToUi::LoadFinished { .. }) => {
                        state.load_finished = true;
                    }
                    Ok(EngineToUi::LoadFailed { error, .. }) => {
                        state.failure = Some(format!("load failed: {error}"));
                        break;
                    }
                    Ok(EngineToUi::FrameReady { frame, .. }) => {
                        state.frame = Some((frame.width, frame.height, frame.pixels.len()));
                    }
                    Ok(EngineToUi::MemoryReport { stats, .. }) => {
                        state.memory = Some(stats);
                    }
                    Ok(_) => {}
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        state.failure = Some("worker exited before load completed".to_string());
                        break;
                    }
                }
            }
        }
        if all_done {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let timeout_ms = timeout.as_millis();
    let mut tabs = Vec::with_capacity(count);
    let mut failures = Vec::new();
    for (index, mut state) in states.into_iter().enumerate() {
        if !state.is_done() {
            let missing = missing_events(
                state.load_finished,
                state.frame.is_some(),
                state.memory.is_some(),
            );
            state.failure = Some(format!(
                "timeout after {timeout_ms}ms waiting for {missing}"
            ));
        }
        if let Some(worker) = state.worker.take() {
            worker.shutdown();
        }
        let tab = index + 1;
        if let Some(reason) = &state.failure {
            failures.push(format!("tab {tab}: {reason}"));
        }
        tabs.push(BenchTabResult {
            tab,
            memory: state.memory,
            frame: state.frame,
            failure: state.failure,
        });
    }

    Ok(BenchTabsReport {
        input_url: url.to_string(),
        viewport: opts.viewport,
        zoom: opts.zoom,
        tabs,
        failures,
    })
}

/// Scroll tile telemetry copied out of the engine after `--bench-scroll`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScrollStatsSummary {
    pub frames: u64,
    pub tile_frames: u64,
    pub fallback_frames: u64,
    pub fallback_budget: u64,
    pub fallback_invalid: u64,
    pub tiles_rendered: u64,
    pub tiles_seeded: u64,
    pub tile_hits: u64,
    pub strip_renders: u64,
    pub overlay_cache_hits: u64,
    pub overlay_cache_misses: u64,
    pub last_budget_bytes: usize,
    pub last_required_bytes: usize,
}

/// Aggregate report for `--bench-scroll`.
#[derive(Debug, Clone)]
pub struct BenchScrollReport {
    /// Requested frame count.
    pub frames: usize,
    /// Resolved input URL.
    pub input_url: String,
    /// Logical viewport size.
    pub viewport: Size,
    /// Page zoom factor.
    pub zoom: f32,
    /// Vertical delta magnitude per frame.
    pub delta_y: f32,
    /// Minimum frame wall time in milliseconds.
    pub min_ms: f64,
    /// Median (nearest-rank p50) frame wall time in milliseconds.
    pub p50_ms: f64,
    /// p95 (nearest-rank) frame wall time in milliseconds.
    pub p95_ms: f64,
    /// Maximum frame wall time in milliseconds.
    pub max_ms: f64,
    /// Frames per second derived from p50 (`1000 / p50_ms`).
    pub fps: f64,
    /// Scroll offset before the first frame.
    pub start_y: f32,
    /// Scroll offset after the last frame.
    pub end_y: f32,
    /// Maximum scrollable vertical offset at the benchmark viewport.
    pub max_scroll_y: f32,
    /// Frames whose scroll offset actually changed.
    pub changed_frames: usize,
    /// Dimensions and byte length of the last delivered frame.
    pub frame_width: u32,
    pub frame_height: u32,
    pub frame_bytes: usize,
    /// Scroll tile counters after the final frame.
    pub stats: ScrollStatsSummary,
    /// Engine-tracked memory after the final frame.
    pub engine_total_bytes: usize,
    /// Recycled frame buffers retained in the engine pool.
    pub frame_pool_buffers: usize,
    pub frame_pool_bytes: usize,
}

impl BenchScrollReport {
    /// Deterministic text report printed by the CLI.
    pub fn format(&self) -> String {
        format!(
            "bench-scroll: frames={} input={} viewport={:.0}x{:.0} zoom={} delta_y={:.1}\n\
             timing_ms: min={:.3} p50={:.3} p95={:.3} max={:.3} fps={:.2}\n\
             scroll: start_y={:.2} end_y={:.2} max_scroll_y={:.2} changed_frames={}\n\
             frame: width={} height={} bytes={}\n\
             tiles: frames={} tile_frames={} fallback_frames={} fallback_budget={} fallback_invalid={} tiles_rendered={} tiles_seeded={} tile_hits={} strip_renders={} overlay_cache_hits={} overlay_cache_misses={} last_budget_bytes={} last_required_bytes={}\n\
             memory: engine_total_bytes={} frame_pool_buffers={} frame_pool_bytes={}\n",
            self.frames,
            self.input_url,
            self.viewport.width,
            self.viewport.height,
            self.zoom,
            self.delta_y,
            self.min_ms,
            self.p50_ms,
            self.p95_ms,
            self.max_ms,
            self.fps,
            self.start_y,
            self.end_y,
            self.max_scroll_y,
            self.changed_frames,
            self.frame_width,
            self.frame_height,
            self.frame_bytes,
            self.stats.frames,
            self.stats.tile_frames,
            self.stats.fallback_frames,
            self.stats.fallback_budget,
            self.stats.fallback_invalid,
            self.stats.tiles_rendered,
            self.stats.tiles_seeded,
            self.stats.tile_hits,
            self.stats.strip_renders,
            self.stats.overlay_cache_hits,
            self.stats.overlay_cache_misses,
            self.stats.last_budget_bytes,
            self.stats.last_required_bytes,
            self.engine_total_bytes,
            self.frame_pool_buffers,
            self.frame_pool_bytes
        )
    }
}

fn percentile(sorted: &[f64], pct: usize) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let n = sorted.len();
    let rank = n.saturating_mul(pct).div_ceil(100).clamp(1, n);
    sorted[rank - 1]
}

/// Run the scroll frame benchmark.
///
/// Loads the input once, then sends `frames` synthetic [`UiToEngine::Scroll`]
/// commands (vertical delta [`BENCH_SCROLL_DELTA_Y`], reversing direction at
/// the top/bottom when the page is shorter than the requested travel). Each
/// frame's wall time covers the engine's `handle_command` call through
/// `FrameReady`; delivered buffers are returned via
/// [`UiToEngine::RecycleFrameBuffer`] like the app does.
pub fn run_bench_scroll(
    input: Option<&str>,
    frames: usize,
    opts: &HeadlessOptions,
) -> Result<BenchScrollReport, String> {
    if frames == 0 {
        return Err("--bench-scroll requires a frame count > 0".to_string());
    }
    let input = input.unwrap_or(DEFAULT_BENCH_SCROLL_INPUT);
    let url = headless::resolve_input(input)?;
    let mut engine = headless::load_page(input, opts)?;
    let tab_id = engine.tab_id();
    let layout_viewport = engine.layout().viewport();
    let content = engine.content_size();
    let max_scroll_y = (content.height - layout_viewport.height).max(0.0);
    if !max_scroll_y.is_finite() || max_scroll_y <= 0.0 {
        return Err(format!(
            "page is not scrollable at viewport {:.0}x{:.0} (content height {:.1}, viewport height {:.1})",
            opts.viewport.width, opts.viewport.height, content.height, layout_viewport.height
        ));
    }

    let start_y = engine.scroll().y;
    let mut y = start_y.clamp(0.0, max_scroll_y);
    let mut forward = true;
    let mut durations_ms: Vec<f64> = Vec::with_capacity(frames);
    let mut changed_frames = 0usize;
    let mut frame_width = 0u32;
    let mut frame_height = 0u32;
    let mut frame_bytes = 0usize;

    for index in 0..frames {
        let mut delta = if forward {
            BENCH_SCROLL_DELTA_Y
        } else {
            -BENCH_SCROLL_DELTA_Y
        };
        if (y + delta).clamp(0.0, max_scroll_y) == y {
            forward = !forward;
            delta = if forward {
                BENCH_SCROLL_DELTA_Y
            } else {
                -BENCH_SCROLL_DELTA_Y
            };
            if (y + delta).clamp(0.0, max_scroll_y) == y {
                return Err(format!(
                    "scroll frame {index} cannot move from offset {y:.2} (max_scroll_y={max_scroll_y:.2})"
                ));
            }
        }
        let before_y = engine.scroll().y;
        let frame_start = Instant::now();
        let events = engine.handle_command(UiToEngine::Scroll {
            tab_id,
            delta_x: 0.0,
            delta_y: delta,
        });
        let elapsed = frame_start.elapsed();
        let after = engine.scroll();
        if (after.y - before_y).abs() < 1.0e-4 {
            return Err(format!(
                "scroll frame {index} did not change the vertical offset (y={before_y:.2}, delta_y={delta:.2})"
            ));
        }
        let Some(frame) = events.into_iter().find_map(|event| match event {
            EngineToUi::FrameReady { frame, .. } => Some(frame),
            _ => None,
        }) else {
            return Err(format!("scroll frame {index} produced no FrameReady event"));
        };
        if frame.pixels.is_empty() {
            return Err(format!(
                "scroll frame {index} produced an empty frame buffer"
            ));
        }
        frame_width = frame.width;
        frame_height = frame.height;
        frame_bytes = frame.pixels.len();
        let _ = engine.handle_command(UiToEngine::RecycleFrameBuffer {
            tab_id,
            pixels: frame.pixels,
        });
        durations_ms.push(elapsed.as_secs_f64() * 1000.0);
        changed_frames += 1;
        y = after.y;
    }

    let mut sorted = durations_ms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let min_ms = sorted.first().copied().unwrap_or(0.0);
    let max_ms = sorted.last().copied().unwrap_or(0.0);
    let p50_ms = percentile(&sorted, 50);
    let p95_ms = percentile(&sorted, 95);
    let fps = if p50_ms > 0.0 { 1000.0 / p50_ms } else { 0.0 };

    let tile = engine.scroll_tile_stats();
    let stats = ScrollStatsSummary {
        frames: tile.frames,
        tile_frames: tile.tile_frames,
        fallback_frames: tile.fallback_frames,
        fallback_budget: tile.fallback_budget,
        fallback_invalid: tile.fallback_invalid,
        tiles_rendered: tile.tiles_rendered,
        tiles_seeded: tile.tiles_seeded,
        tile_hits: tile.tile_hits,
        strip_renders: tile.strip_renders,
        overlay_cache_hits: tile.overlay_cache_hits,
        overlay_cache_misses: tile.overlay_cache_misses,
        last_budget_bytes: tile.last_budget_bytes,
        last_required_bytes: tile.last_required_bytes,
    };
    let pool = engine.frame_pool_stats();
    let engine_total_bytes = engine.memory_stats().total_bytes();

    Ok(BenchScrollReport {
        frames,
        input_url: url.to_string(),
        viewport: opts.viewport,
        zoom: opts.zoom,
        delta_y: BENCH_SCROLL_DELTA_Y,
        min_ms,
        p50_ms,
        p95_ms,
        max_ms,
        fps,
        start_y,
        end_y: engine.scroll().y,
        max_scroll_y,
        changed_frames,
        frame_width,
        frame_height,
        frame_bytes,
        stats,
        engine_total_bytes,
        frame_pool_buffers: pool.buffered,
        frame_pool_bytes: pool.buffered_bytes,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_html(label: &str, html: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "browser-bench-{label}-{}-{nanos}.html",
            std::process::id()
        ));
        std::fs::write(&path, html).unwrap();
        path
    }

    fn small_opts() -> HeadlessOptions {
        HeadlessOptions {
            viewport: Size::new(320.0, 240.0),
            ..HeadlessOptions::default()
        }
    }

    #[test]
    fn bench_scroll_measures_each_frame_and_recycles_buffers() {
        let path = temp_html(
            "scroll",
            "<!doctype html><html><body style=\"margin:0\">\
             <div style=\"height:4000px;background:#336699\">tall</div></body></html>",
        );
        let input = path.to_string_lossy().into_owned();
        let report = run_bench_scroll(Some(&input), 4, &small_opts()).unwrap();
        assert_eq!(report.frames, 4);
        assert_eq!(report.changed_frames, 4);
        assert_eq!(report.stats.frames, 4);
        assert!(report.start_y.abs() < f32::EPSILON);
        assert!((report.end_y - 384.0).abs() < 1.0, "end_y={}", report.end_y);
        assert!(report.max_scroll_y > 3000.0);
        assert_eq!(report.frame_width, 320);
        assert_eq!(report.frame_height, 240);
        assert_eq!(report.frame_bytes, 320 * 240 * 4);
        assert!(report.min_ms >= 0.0 && report.min_ms <= report.p50_ms);
        assert!(report.p50_ms <= report.p95_ms && report.p95_ms <= report.max_ms);
        assert!(report.fps > 0.0);
        assert_eq!(report.frame_pool_buffers, 1);
        let text = report.format();
        assert!(text.contains("bench-scroll: frames=4"));
        assert!(text.contains("tiles: frames=4"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn bench_scroll_reverses_on_short_pages() {
        let path = temp_html(
            "short",
            "<!doctype html><html><body style=\"margin:0\">\
             <div style=\"height:400px;background:#cc6600\">short</div></body></html>",
        );
        let input = path.to_string_lossy().into_owned();
        let report = run_bench_scroll(Some(&input), 4, &small_opts()).unwrap();
        assert_eq!(report.changed_frames, 4);
        assert!(report.max_scroll_y > 0.0);
        assert!(report.end_y >= 0.0 && report.end_y <= report.max_scroll_y + 0.01);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn bench_scroll_rejects_unscrollable_pages_and_zero_frames() {
        let path = temp_html(
            "tiny",
            "<!doctype html><html><body><p>tiny</p></body></html>",
        );
        let input = path.to_string_lossy().into_owned();
        let error = run_bench_scroll(Some(&input), 1, &small_opts()).unwrap_err();
        assert!(error.contains("not scrollable"), "error: {error}");
        let error = run_bench_scroll(Some(&input), 0, &small_opts()).unwrap_err();
        assert!(error.contains("frame count > 0"), "error: {error}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn bench_tabs_reports_engine_memory_for_every_tab() {
        let path = temp_html(
            "tabs",
            "<!doctype html><html><body><h1>Hello</h1><p>Benchmark tab</p></body></html>",
        );
        let input = path.to_string_lossy().into_owned();
        let report = run_bench_tabs(Some(&input), 2, &small_opts()).unwrap();
        assert_eq!(report.tabs.len(), 2);
        assert!(report.is_ok(), "failures: {:?}", report.failures);
        let mut expected = 0usize;
        for (index, tab) in report.tabs.iter().enumerate() {
            assert_eq!(tab.tab, index + 1);
            let memory = tab.memory.as_ref().unwrap();
            assert!(memory.total_bytes() > 0);
            assert_eq!(tab.frame, Some((320, 240, 320 * 240 * 4)));
            expected = expected.saturating_add(memory.total_bytes());
        }
        assert_eq!(report.summed_memory().total_bytes(), expected);
        let text = report.format();
        assert!(text.contains("bench-tabs: tabs=2"));
        assert!(text.contains("sum: measured_tabs=2 total_bytes="));
        assert!(text.contains("failures=0"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn bench_tabs_times_out_and_reports_failures() {
        let path = temp_html(
            "timeout",
            "<!doctype html><html><body><p>slow</p></body></html>",
        );
        let input = path.to_string_lossy().into_owned();
        let report =
            run_bench_tabs_with_timeout(Some(&input), 1, &small_opts(), Duration::ZERO).unwrap();
        assert!(!report.is_ok());
        assert_eq!(report.failures.len(), 1);
        assert!(
            report.failures[0]
                .contains("timeout after 0ms waiting for LoadFinished,FrameReady,MemoryReport"),
            "failures: {:?}",
            report.failures
        );
        assert!(report.tabs[0].memory.is_none());
        let text = report.format();
        assert!(text.contains("tab 1: status=failed"));
        assert!(text.contains("failures=1"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn bench_tabs_rejects_missing_input() {
        let error = run_bench_tabs(
            Some("/nonexistent/browser-bench-missing.html"),
            1,
            &small_opts(),
        )
        .unwrap_err();
        assert!(error.contains("not found"), "error: {error}");
        let error = run_bench_tabs(Some("about:blank"), 0, &small_opts()).unwrap_err();
        assert!(error.contains("tab count > 0"), "error: {error}");
    }
}
