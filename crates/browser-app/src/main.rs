#![forbid(unsafe_code)]
//! Binary entry point for the Browser application.
//!
//! Initializes the mimalloc global allocator and tracing subscriber, parses
//! CLI options and either runs a headless command (`--dump-dom`,
//! `--dump-layout`, `--headless-render`) before any windowing initialization or
//! starts the `winit` GUI event loop.

mod app;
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

fn main() -> ExitCode {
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

fn run_headless(cli: &Cli) -> anyhow::Result<()> {
    let (width, height) = cli.headless_viewport();
    let opts = HeadlessOptions {
        viewport: Size::new(width, height),
        scale_factor: 1.0,
        zoom: cli.zoom,
        config: load_config(),
        use_disk_cache: false,
    };
    let input = cli
        .input
        .as_deref()
        .ok_or_else(|| anyhow!("missing URL_OR_PATH argument"))?;
    match &cli.mode {
        Mode::DumpDom => {
            let dom = headless::dump_dom(input, &opts).map_err(|error| anyhow!("{error}"))?;
            write_stdout(&dom)?;
        }
        Mode::DumpLayout => {
            let layout = headless::dump_layout(input, &opts).map_err(|error| anyhow!("{error}"))?;
            write_stdout(&layout)?;
        }
        Mode::HeadlessRender(path) => {
            let png = headless::render_png(input, &opts).map_err(|error| anyhow!("{error}"))?;
            std::fs::write(path, &png)
                .with_context(|| format!("failed to write {}", path.display()))?;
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
