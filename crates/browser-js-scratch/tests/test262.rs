#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

//! Hermetic test262 harness scaffold.
//!
//! The harness runs `.js` files from a test262 checkout when `TEST262_DIR` is
//! set. Without it the env-driven test skips cleanly. The same runner is
//! exercised hermetically against `tests/test262_fixture` so the harness code
//! itself is covered without downloading test262.
//!
//! Optional environment variables:
//! - `TEST262_FILTER`: only run files whose relative path contains this text.
//! - `TEST262_LIMIT`: stop after running this many files.
//! - `TEST262_STRICT=1`: fail the test when any supported-syntax file fails.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use browser_js_scratch::Runtime;

#[derive(Debug, Default, Clone, Copy)]
struct Summary {
    passed: usize,
    failed: usize,
    skipped: usize,
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("js") {
            out.push(path);
        }
    }
}

/// Test262 files that need harness includes, modules, async or raw parsing are
/// skipped by this scaffold because the engine subset does not support them.
fn should_skip(source: &str, relative: &str) -> bool {
    if relative.contains("harness") || relative.starts_with('_') {
        return true;
    }
    let Some(start) = source.find("/*---") else {
        return false;
    };
    let Some(end_offset) = source[start..].find("---*/") else {
        return false;
    };
    let metadata = &source[start..start + end_offset];
    if metadata.contains("includes:") {
        return true;
    }
    if let Some(flags_start) = metadata.find("flags:") {
        let flags = &metadata[flags_start..];
        if flags.contains("module") || flags.contains("async") || flags.contains("raw") {
            return true;
        }
    }
    false
}

fn run_dir(root: &Path) -> Summary {
    let test_root = if root.join("test").is_dir() {
        root.join("test")
    } else {
        root.to_path_buf()
    };
    let mut files = Vec::new();
    collect_files(&test_root, &mut files);
    let filter = env::var("TEST262_FILTER").ok();
    let limit = env::var("TEST262_LIMIT")
        .ok()
        .and_then(|value| value.parse::<usize>().ok());
    let mut summary = Summary::default();
    let mut ran = 0usize;
    for path in files {
        let relative = path
            .strip_prefix(&test_root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if let Some(filter) = &filter
            && !relative.contains(filter.as_str())
        {
            continue;
        }
        if let Some(limit) = limit
            && ran >= limit
        {
            break;
        }
        let Ok(source) = fs::read_to_string(&path) else {
            summary.skipped += 1;
            continue;
        };
        if should_skip(&source, &relative) {
            summary.skipped += 1;
            continue;
        }
        ran += 1;
        let mut runtime = Runtime::new();
        match runtime.eval(&source, &relative) {
            Ok(_) => summary.passed += 1,
            Err(error) => {
                if env::var("TEST262_VERBOSE").is_ok() {
                    eprintln!("FAIL {relative}: {error}");
                }
                summary.failed += 1;
            }
        }
    }
    summary
}

#[test]
fn harness_runs_fixture_directory() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/test262_fixture");
    let summary = run_dir(&fixture);
    assert_eq!(summary.passed, 2, "fixture summary: {summary:?}");
    assert_eq!(summary.failed, 0, "fixture summary: {summary:?}");
    assert_eq!(summary.skipped, 1, "fixture summary: {summary:?}");
}

#[test]
fn test262_env_run_or_skip() {
    let Ok(dir) = env::var("TEST262_DIR") else {
        eprintln!("TEST262_DIR not set; skipping test262 corpus run");
        return;
    };
    let root = Path::new(&dir);
    if !root.is_dir() {
        eprintln!("TEST262_DIR={dir} is not a directory; skipping test262 corpus run");
        return;
    }
    let summary = run_dir(root);
    eprintln!(
        "test262 summary: passed={} failed={} skipped={}",
        summary.passed, summary.failed, summary.skipped
    );
    if env::var("TEST262_STRICT").ok().as_deref() == Some("1") {
        assert_eq!(summary.failed, 0, "test262 failures: {summary:?}");
    }
    assert!(
        summary.passed + summary.failed + summary.skipped > 0,
        "TEST262_DIR={dir} contained no runnable files"
    );
}
