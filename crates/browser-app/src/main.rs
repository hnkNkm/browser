#![deny(unsafe_code)]
//! Binary entry point for the Browser application.
//!
//! Initializes the mimalloc global allocator and tracing subscriber, parses
//! CLI options and either runs a headless command (`--dump-dom`,
//! `--dump-layout`, `--headless-render`, `--bench-tabs`, `--bench-scroll`)
//! before any windowing initialization or starts the `winit` GUI event loop.

mod app;
mod bench;
mod cli;
mod compose;
mod session;
mod tabs;

use std::io::Write;
use std::process::ExitCode;

use anyhow::{Context, anyhow};
use browser_common::Size;
use browser_engine::headless::{self, HeadlessOptions};
use browser_storage::Config;
use tracing_subscriber::EnvFilter;

use crate::cli::{Cli, CliOutcome, Mode};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// Tune mimalloc for low idle RSS before any Rust allocation happens.
///
/// mimalloc normally keeps arenas eagerly committed and delays purging freed
/// pages, which leaves the process RSS high after short-lived startup
/// allocations. Setting `mi_option_arena_eager_commit` = 0 and
/// `mi_option_purge_delay` = 0 matches running with
/// `MIMALLOC_ARENA_EAGER_COMMIT=0 MIMALLOC_PURGE_DELAY=0` before startup, which
/// cuts idle 1-tab `about:blank` RSS substantially (verified experimentally).
///
/// Calling this at the start of `main()` alone proved too late: dependency
/// constructors (e.g. in the windowing stack) had already initialized mimalloc
/// arenas, so RSS only dropped to ~44 MB instead of the ~35 MB seen when the
/// equivalent environment variables were set before the process started. The
/// `.init_array` constructor below therefore applies the options first; the
/// call at the top of `main()` remains as a harmless fallback for linkers that
/// strip constructors.
///
/// This FFI call is the only `unsafe` in the application crate; everything else
/// stays under `#![deny(unsafe_code)]`.
#[allow(unsafe_code)]
fn configure_mimalloc() {
    use mimalloc::sys::{
        mi_option_arena_eager_commit, mi_option_purge_delay, mi_option_set, mi_option_set_enabled,
    };

    // SAFETY: `mi_option_set_enabled` and `mi_option_set` are plain C setters
    // over mimalloc's global option table with no pointer arguments. They are
    // invoked on the main thread before normal Rust runtime allocations (via
    // the `.init_array` constructor below), using option ids/types from
    // libmimalloc-sys 3.7.3.
    unsafe {
        mi_option_set_enabled(mi_option_arena_eager_commit, false);
        mi_option_set(mi_option_purge_delay, 0);
    }
}

/// Apply mimalloc tuning as an ELF `.init_array` / Mach-O constructor so the
/// options take effect before any dependency constructor allocates through
/// the global allocator.
#[ctor::ctor(unsafe)]
fn init_mimalloc() {
    configure_mimalloc();
}

fn main() -> ExitCode {
    configure_mimalloc();
    match run() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::from(1)
        }
    }
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}

fn load_config() -> Config {
    match Config::load_default() {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, "failed to load configuration; using defaults");
            Config::default()
        }
    }
}

fn run() -> anyhow::Result<ExitCode> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let outcome = match cli::parse(args) {
        Ok(outcome) => outcome,
        Err(error) => {
            eprintln!("error: {error}\n\n{}", cli::usage());
            return Ok(ExitCode::from(2));
        }
    };
    match outcome {
        CliOutcome::Help => {
            print!("{}", cli::usage());
            Ok(ExitCode::from(0))
        }
        CliOutcome::Version => {
            println!("{}", cli::version_string());
            Ok(ExitCode::from(0))
        }
        CliOutcome::Run(cli) => run_cli(cli),
    }
}

fn run_cli(cli: Cli) -> anyhow::Result<ExitCode> {
    init_tracing();
    if cli.mode == Mode::Gui {
        app::run(cli)?;
        return Ok(ExitCode::from(0));
    }
    run_headless(&cli)?;
    Ok(ExitCode::from(0))
}

fn required_input(cli: &Cli) -> anyhow::Result<&str> {
    cli.input
        .as_deref()
        .ok_or_else(|| anyhow!("missing URL_OR_PATH argument"))
}

fn run_headless(cli: &Cli) -> anyhow::Result<()> {
    let (width, height) = cli.headless_viewport();
    let opts = HeadlessOptions {
        viewport: Size::new(width, height),
        scale_factor: 1.0,
        zoom: cli.zoom,
        config: load_config(),
        use_disk_cache: false,
    };
    match &cli.mode {
        Mode::DumpDom => {
            let input = required_input(cli)?;
            let dom = headless::dump_dom(input, &opts).map_err(|error| anyhow!("{error}"))?;
            write_stdout(&dom)?;
        }
        Mode::DumpLayout => {
            let input = required_input(cli)?;
            let layout = headless::dump_layout(input, &opts).map_err(|error| anyhow!("{error}"))?;
            write_stdout(&layout)?;
        }
        Mode::HeadlessRender(path) => {
            let input = required_input(cli)?;
            let png = headless::render_png(input, &opts).map_err(|error| anyhow!("{error}"))?;
            std::fs::write(path, &png)
                .with_context(|| format!("failed to write {}", path.display()))?;
        }
        Mode::BenchTabs(count) => {
            let report = bench::run_bench_tabs(cli.input.as_deref(), *count, &opts)
                .map_err(|error| anyhow!("{error}"))?;
            write_stdout(&report.format())?;
            if !report.is_ok() {
                return Err(anyhow!(
                    "bench-tabs failed: {} tab(s) failed",
                    report.failures.len()
                ));
            }
        }
        Mode::BenchScroll(frames) => {
            let report = bench::run_bench_scroll(cli.input.as_deref(), *frames, &opts)
                .map_err(|error| anyhow!("{error}"))?;
            write_stdout(&report.format())?;
        }
        Mode::Gui => {}
    }
    Ok(())
}

fn write_stdout(text: &str) -> anyhow::Result<()> {
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(text.as_bytes())
        .context("failed to write to stdout")?;
    if !text.ends_with('\n') {
        lock.write_all(b"\n").context("failed to write to stdout")?;
    }
    lock.flush().context("failed to flush stdout")?;
    Ok(())
}
