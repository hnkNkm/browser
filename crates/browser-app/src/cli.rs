//! Manual command-line parsing (no clap dependency).
//!
//! Supports the GUI launch plus the headless verification modes described in
//! docs/09: `--dump-dom`, `--dump-layout`, `--headless-render <png>` and the
//! headless benchmark modes `--bench-tabs <N>` / `--bench-scroll <FRAMES>`.

use std::fmt;
use std::path::PathBuf;

use browser_common::app_info::{APP_NAME, BINARY_NAME};

/// Default page zoom factor.
pub const DEFAULT_ZOOM: f32 = 1.0;
/// Default GUI window inner size (logical pixels).
pub const DEFAULT_WINDOW_WIDTH: u32 = 1200;
/// Default GUI window inner size (logical pixels).
pub const DEFAULT_WINDOW_HEIGHT: u32 = 800;
/// Default headless viewport width when `--window-size` is omitted.
pub const HEADLESS_DEFAULT_WIDTH: u32 = 1024;
/// Default headless viewport height when `--window-size` is omitted.
pub const HEADLESS_DEFAULT_HEIGHT: u32 = 768;
/// Maximum tab count accepted by `--bench-tabs` (defensive cap).
pub const MAX_BENCH_TABS: usize = 64;
/// Maximum frame count accepted by `--bench-scroll` (defensive cap).
pub const MAX_BENCH_FRAMES: usize = 100_000;

/// Logical window / headless viewport size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSize {
    /// Width in logical pixels.
    pub width: u32,
    /// Height in logical pixels.
    pub height: u32,
}

impl WindowSize {
    /// Construct a window size.
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// Which top-level mode the process should run in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Open the GUI window.
    Gui,
    /// Print the loaded document's DOM to stdout and exit.
    DumpDom,
    /// Print the layout tree as JSON to stdout and exit.
    DumpLayout,
    /// Render the page headlessly and write PNG bytes to this path.
    HeadlessRender(PathBuf),
    /// Load the input in N tab engines and report per-tab memory.
    BenchTabs(usize),
    /// Load the input, scroll for N frames and report frame timing.
    BenchScroll(usize),
}

/// Parsed command-line options.
#[derive(Debug, Clone, PartialEq)]
pub struct Cli {
    /// Selected run mode.
    pub mode: Mode,
    /// Optional URL / file path / search query input.
    pub input: Option<String>,
    /// Explicit `--window-size` value, when supplied.
    pub window_size: Option<WindowSize>,
    /// Page zoom factor (`1.0` = 100%).
    pub zoom: f32,
}

impl Cli {
    /// Window inner size for the GUI (defaults to 1200x800).
    pub fn gui_window_size(&self) -> WindowSize {
        self.window_size
            .unwrap_or(WindowSize::new(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT))
    }

    /// Headless page viewport: explicit `--window-size` or 1024x768.
    pub fn headless_viewport(&self) -> (f32, f32) {
        match self.window_size {
            Some(size) => (size.width as f32, size.height as f32),
            None => (
                HEADLESS_DEFAULT_WIDTH as f32,
                HEADLESS_DEFAULT_HEIGHT as f32,
            ),
        }
    }
}

/// Result of parsing arguments that may short-circuit before running.
#[derive(Debug, Clone, PartialEq)]
pub enum CliOutcome {
    /// Run with the parsed options.
    Run(Cli),
    /// Print the version to stdout and exit 0.
    Version,
    /// Print usage to stdout and exit 0.
    Help,
}

/// Command-line usage error (printed to stderr, exit code 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    message: String,
}

impl CliError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

/// Version line printed by `--version`.
pub fn version_string() -> String {
    format!("{} {}", APP_NAME, env!("CARGO_PKG_VERSION"))
}

/// Usage/help text printed by `--help` and on usage errors.
pub fn usage() -> String {
    let bin = BINARY_NAME;
    format!(
        "\
{APP_NAME} — minimal web browser

Usage:
  {bin} [OPTIONS] [URL_OR_PATH]
  {bin} --dump-dom [OPTIONS] URL_OR_PATH
  {bin} --dump-layout [OPTIONS] URL_OR_PATH
  {bin} --headless-render <OUT.png> [OPTIONS] URL_OR_PATH
  {bin} --bench-tabs <N> [OPTIONS] [URL_OR_PATH]
  {bin} --bench-scroll <FRAMES> [OPTIONS] [URL_OR_PATH]

Options:
  --dump-dom                  Print the loaded document's DOM to stdout and exit
  --dump-layout               Print the layout tree as JSON to stdout and exit
  --headless-render <OUT.png> Render the page headlessly and write a PNG file
  --bench-tabs <N>            Headless: load the input in N tabs (1..=64) and
                              print per-tab and total engine memory
                              (default input: browser-engine basic.html fixture)
  --bench-scroll <FRAMES>     Headless: load the input, send FRAMES scroll
                              steps (1..=100000) and print frame timing and
                              scroll tile counters (default input: long.html)
  --window-size <WxH>         Window inner size in logical pixels (GUI default
                              1200x800; headless viewport defaults to 1024x768
                              and uses WxH directly when given)
  --zoom <FACTOR>             Page zoom factor (default 1.0)
  --version                   Print version and exit
  --help                      Print this help and exit
  --                          End of options; treat remaining arguments as input

URL_OR_PATH may be a URL, a local HTML file path, or a search query.
"
    )
}

fn take_value(iter: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, CliError> {
    iter.next()
        .ok_or_else(|| CliError::new(format!("{flag} requires a value")))
}

fn parse_window_size(value: &str) -> Result<WindowSize, CliError> {
    let trimmed = value.trim();
    let Some((width, height)) = trimmed.split_once(['x', 'X']) else {
        return Err(CliError::new(format!(
            "invalid --window-size value '{value}' (expected WxH, e.g. 1200x800)"
        )));
    };
    let width = width.parse::<u32>().map_err(|_| {
        CliError::new(format!(
            "invalid --window-size width in '{value}' (expected positive integers)"
        ))
    })?;
    let height = height.parse::<u32>().map_err(|_| {
        CliError::new(format!(
            "invalid --window-size height in '{value}' (expected positive integers)"
        ))
    })?;
    if width == 0 || height == 0 {
        return Err(CliError::new(format!(
            "invalid --window-size value '{value}' (width and height must be > 0)"
        )));
    }
    Ok(WindowSize::new(width, height))
}

fn parse_zoom(value: &str) -> Result<f32, CliError> {
    let zoom = value.trim().parse::<f32>().map_err(|_| {
        CliError::new(format!(
            "invalid --zoom value '{value}' (expected a number)"
        ))
    })?;
    if !zoom.is_finite() || zoom <= 0.0 {
        return Err(CliError::new(format!(
            "invalid --zoom value '{value}' (must be a positive number)"
        )));
    }
    Ok(zoom)
}

fn parse_positive_count(flag: &str, value: &str, max: usize) -> Result<usize, CliError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.starts_with("--") {
        return Err(CliError::new(format!("{flag} requires a positive count")));
    }
    let count = trimmed.parse::<usize>().map_err(|_| {
        CliError::new(format!(
            "invalid {flag} value '{value}' (expected a positive integer)"
        ))
    })?;
    if count == 0 {
        return Err(CliError::new(format!(
            "invalid {flag} value '{value}' (count must be > 0)"
        )));
    }
    if count > max {
        return Err(CliError::new(format!(
            "invalid {flag} value '{value}' (maximum is {max})"
        )));
    }
    Ok(count)
}

/// Parse arguments (excluding argv[0]).
///
/// Options and the positional input may appear in any order; `--` ends option
/// parsing. Unknown flags, missing values, invalid dimensions and missing
/// headless inputs are reported as [`CliError`].
pub fn parse<I>(args: I) -> Result<CliOutcome, CliError>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    let mut dump_dom = false;
    let mut dump_layout = false;
    let mut render_out: Option<PathBuf> = None;
    let mut bench_tabs: Option<usize> = None;
    let mut bench_scroll: Option<usize> = None;
    let mut window_size: Option<WindowSize> = None;
    let mut zoom = DEFAULT_ZOOM;
    let mut input: Option<String> = None;
    let mut end_of_options = false;

    while let Some(arg) = iter.next() {
        if !end_of_options {
            match arg.as_str() {
                "--" => {
                    end_of_options = true;
                    continue;
                }
                "--help" | "-h" => return Ok(CliOutcome::Help),
                "--version" | "-V" => return Ok(CliOutcome::Version),
                "--dump-dom" => {
                    if dump_dom {
                        return Err(CliError::new("--dump-dom specified more than once"));
                    }
                    dump_dom = true;
                    continue;
                }
                "--dump-layout" => {
                    if dump_layout {
                        return Err(CliError::new("--dump-layout specified more than once"));
                    }
                    dump_layout = true;
                    continue;
                }
                "--headless-render" => {
                    if render_out.is_some() {
                        return Err(CliError::new("--headless-render specified more than once"));
                    }
                    let value = take_value(&mut iter, "--headless-render <OUT.png>")?;
                    if value.is_empty() || value == "--" || value.starts_with("--") {
                        return Err(CliError::new(
                            "--headless-render requires an output PNG path",
                        ));
                    }
                    render_out = Some(PathBuf::from(value));
                    continue;
                }
                "--bench-tabs" => {
                    if bench_tabs.is_some() {
                        return Err(CliError::new("--bench-tabs specified more than once"));
                    }
                    let value = take_value(&mut iter, "--bench-tabs <N>")?;
                    bench_tabs = Some(parse_positive_count(
                        "--bench-tabs",
                        &value,
                        MAX_BENCH_TABS,
                    )?);
                    continue;
                }
                "--bench-scroll" => {
                    if bench_scroll.is_some() {
                        return Err(CliError::new("--bench-scroll specified more than once"));
                    }
                    let value = take_value(&mut iter, "--bench-scroll <FRAMES>")?;
                    bench_scroll = Some(parse_positive_count(
                        "--bench-scroll",
                        &value,
                        MAX_BENCH_FRAMES,
                    )?);
                    continue;
                }
                "--window-size" => {
                    let value = take_value(&mut iter, "--window-size <WxH>")?;
                    window_size = Some(parse_window_size(&value)?);
                    continue;
                }
                "--zoom" => {
                    let value = take_value(&mut iter, "--zoom <FACTOR>")?;
                    zoom = parse_zoom(&value)?;
                    continue;
                }
                _ => {}
            }
            if arg.starts_with('-') && arg != "-" {
                return Err(CliError::new(format!("unknown option '{arg}'")));
            }
        }
        if input.is_some() {
            return Err(CliError::new(format!(
                "unexpected extra argument '{arg}' (only one URL_OR_PATH is accepted)"
            )));
        }
        input = Some(arg);
    }

    let mode_count = usize::from(dump_dom)
        + usize::from(dump_layout)
        + usize::from(render_out.is_some())
        + usize::from(bench_tabs.is_some())
        + usize::from(bench_scroll.is_some());
    if mode_count > 1 {
        return Err(CliError::new(
            "--dump-dom, --dump-layout, --headless-render, --bench-tabs and --bench-scroll are mutually exclusive",
        ));
    }
    let mode = if dump_dom {
        Mode::DumpDom
    } else if dump_layout {
        Mode::DumpLayout
    } else if let Some(path) = render_out {
        Mode::HeadlessRender(path)
    } else if let Some(count) = bench_tabs {
        Mode::BenchTabs(count)
    } else if let Some(frames) = bench_scroll {
        Mode::BenchScroll(frames)
    } else {
        Mode::Gui
    };
    if matches!(
        mode,
        Mode::DumpDom | Mode::DumpLayout | Mode::HeadlessRender(_)
    ) && input.is_none()
    {
        return Err(CliError::new("missing URL_OR_PATH argument"));
    }

    Ok(CliOutcome::Run(Cli {
        mode,
        input,
        window_size,
        zoom,
    }))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::field_reassign_with_default
)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<CliOutcome, CliError> {
        parse(args.iter().map(|s| (*s).to_string()))
    }

    fn run(args: &[&str]) -> Cli {
        match parse_args(args) {
            Ok(CliOutcome::Run(cli)) => cli,
            other => panic!("expected Run, got {other:?}"),
        }
    }

    #[test]
    fn gui_defaults_and_input_order() {
        let cli = run(&[]);
        assert_eq!(cli.mode, Mode::Gui);
        assert_eq!(cli.input, None);
        assert_eq!(cli.window_size, None);
        assert_eq!(cli.gui_window_size(), WindowSize::new(1200, 800));
        assert_eq!(cli.zoom, 1.0);

        let cli = run(&["example.com"]);
        assert_eq!(cli.mode, Mode::Gui);
        assert_eq!(cli.input.as_deref(), Some("example.com"));

        let cli = run(&["--window-size", "800x600", "example.com", "--zoom", "1.5"]);
        assert_eq!(cli.input.as_deref(), Some("example.com"));
        assert_eq!(cli.window_size, Some(WindowSize::new(800, 600)));
        assert_eq!(cli.zoom, 1.5);
    }

    #[test]
    fn flags_before_and_after_positional() {
        let cli = run(&["page.html", "--dump-dom"]);
        assert_eq!(cli.mode, Mode::DumpDom);
        assert_eq!(cli.input.as_deref(), Some("page.html"));

        let cli = run(&["--dump-layout", "--window-size", "640X480", "page.html"]);
        assert_eq!(cli.mode, Mode::DumpLayout);
        assert_eq!(cli.window_size, Some(WindowSize::new(640, 480)));
        assert_eq!(cli.headless_viewport(), (640.0, 480.0));

        let cli = run(&[]);
        assert_eq!(cli.headless_viewport(), (1024.0, 768.0));

        let cli = run(&[
            "page.html",
            "--headless-render",
            "/tmp/out.png",
            "--zoom",
            "2",
        ]);
        assert_eq!(
            cli.mode,
            Mode::HeadlessRender(PathBuf::from("/tmp/out.png"))
        );
        assert_eq!(cli.input.as_deref(), Some("page.html"));
        assert_eq!(cli.zoom, 2.0);
    }

    #[test]
    fn end_of_options_treats_rest_as_input() {
        let cli = run(&["--", "--dump-dom"]);
        assert_eq!(cli.mode, Mode::Gui);
        assert_eq!(cli.input.as_deref(), Some("--dump-dom"));

        let cli = run(&["--dump-dom", "--", "-odd-name.html"]);
        assert_eq!(cli.mode, Mode::DumpDom);
        assert_eq!(cli.input.as_deref(), Some("-odd-name.html"));
    }

    #[test]
    fn help_and_version_short_circuit() {
        assert_eq!(parse_args(&["--help"]).unwrap(), CliOutcome::Help);
        assert_eq!(parse_args(&["--version"]).unwrap(), CliOutcome::Version);
        assert_eq!(parse_args(&["-h"]).unwrap(), CliOutcome::Help);
        assert_eq!(parse_args(&["-V"]).unwrap(), CliOutcome::Version);
        assert!(usage().contains("--headless-render"));
        assert!(version_string().starts_with(APP_NAME));
    }

    #[test]
    fn errors_on_bad_usage() {
        assert!(parse_args(&["--nope"]).is_err());
        assert!(parse_args(&["--dump-dom"]).is_err());
        assert!(parse_args(&["--dump-layout", "--window-size", "800x600"]).is_err());
        assert!(parse_args(&["--headless-render"]).is_err());
        assert!(parse_args(&["--headless-render", "--zoom", "2", "page.html"]).is_err());
        assert!(parse_args(&["--dump-dom", "--dump-layout", "page.html"]).is_err());
        assert!(parse_args(&["--dump-dom", "--headless-render", "out.png", "page.html"]).is_err());
        assert!(parse_args(&["a.html", "b.html"]).is_err());
        assert!(parse_args(&["--window-size", "0x600", "page.html"]).is_err());
        assert!(parse_args(&["--window-size", "800", "page.html"]).is_err());
        assert!(parse_args(&["--window-size", "axb", "page.html"]).is_err());
        assert!(parse_args(&["--zoom", "0", "page.html"]).is_err());
        assert!(parse_args(&["--zoom", "nan", "page.html"]).is_err());
        assert!(parse_args(&["--zoom"]).is_err());
        assert!(parse_args(&["--dump-dom", "--dump-dom", "page.html"]).is_err());
    }

    #[test]
    fn bench_flags_parse_with_optional_input() {
        let cli = run(&["--bench-tabs", "10"]);
        assert_eq!(cli.mode, Mode::BenchTabs(10));
        assert_eq!(cli.input, None);
        assert_eq!(cli.headless_viewport(), (1024.0, 768.0));

        let cli = run(&["--bench-tabs", "3", "page.html"]);
        assert_eq!(cli.mode, Mode::BenchTabs(3));
        assert_eq!(cli.input.as_deref(), Some("page.html"));

        let cli = run(&[
            "page.html",
            "--bench-scroll",
            "60",
            "--window-size",
            "3840x2160",
        ]);
        assert_eq!(cli.mode, Mode::BenchScroll(60));
        assert_eq!(cli.input.as_deref(), Some("page.html"));
        assert_eq!(cli.window_size, Some(WindowSize::new(3840, 2160)));
        assert_eq!(cli.headless_viewport(), (3840.0, 2160.0));

        assert!(usage().contains("--bench-tabs"));
        assert!(usage().contains("--bench-scroll"));
    }

    #[test]
    fn bench_flags_reject_bad_usage() {
        assert!(parse_args(&["--bench-tabs"]).is_err());
        assert!(parse_args(&["--bench-tabs", "--bench-scroll", "2"]).is_err());
        assert!(parse_args(&["--bench-tabs", "0"]).is_err());
        assert!(parse_args(&["--bench-tabs", "-1"]).is_err());
        assert!(parse_args(&["--bench-tabs", "abc"]).is_err());
        assert!(parse_args(&["--bench-tabs", "65"]).is_err());
        assert!(parse_args(&["--bench-tabs", "2", "--bench-tabs", "3"]).is_err());
        assert!(parse_args(&["--bench-scroll"]).is_err());
        assert!(parse_args(&["--bench-scroll", "0"]).is_err());
        assert!(parse_args(&["--bench-scroll", "x"]).is_err());
        assert!(parse_args(&["--bench-scroll", "100001"]).is_err());
        assert!(parse_args(&["--bench-scroll", "2", "--bench-scroll", "3"]).is_err());
        assert!(parse_args(&["--bench-tabs", "2", "--dump-dom", "page.html"]).is_err());
        assert!(parse_args(&["--bench-scroll", "2", "--headless-render", "out.png", "p"]).is_err());
        assert!(parse_args(&["--bench-tabs", "2", "--bench-scroll", "3"]).is_err());
    }
}
