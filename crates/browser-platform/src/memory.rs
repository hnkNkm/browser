//! Process memory reporting used by the tab suspend manager and `about:memory`.

/// Resident set size (RSS) of the current process in bytes.
///
/// - Linux: reads `/proc/self/statm` (resident pages × assumed 4 KiB page size).
/// - macOS: runs `ps -o rss= -p <pid>` (KiB → bytes).
/// - Other platforms: returns `None`.
///
/// Returns `None` if the measurement source is unavailable; never panics.
#[cfg(target_os = "linux")]
pub fn rss_bytes() -> Option<u64> {
    const PAGE_SIZE_BYTES: u64 = 4096;
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages = statm.split_whitespace().nth(1)?.parse::<u64>().ok()?;
    Some(resident_pages.saturating_mul(PAGE_SIZE_BYTES))
}

/// Resident set size (RSS) of the current process in bytes.
#[cfg(target_os = "macos")]
pub fn rss_bytes() -> Option<u64> {
    let pid = std::process::id().to_string();
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let kib = text.trim().parse::<u64>().ok()?;
    Some(kib.saturating_mul(1024))
}

/// Resident set size (RSS) of the current process in bytes.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn rss_bytes() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn rss_is_positive_on_linux() {
        let rss = rss_bytes().expect("reading /proc/self/statm should work on Linux");
        assert!(rss > 0);
    }
}
