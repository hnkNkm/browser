//! Static internal `about:` pages (`about:blank`, `about:newtab`,
//! `about:settings`, `about:memory`).

use browser_common::{SecurityState, TabMemoryStats, Url};
use browser_storage::Config;

use crate::cache::CacheStats;
use crate::request::ResourceResponse;
use crate::util::escape_html;

/// Runtime data rendered by internal pages.
#[derive(Debug, Clone, Default)]
pub struct AboutContext {
    /// Persistent browser configuration (settings page).
    pub config: Option<Config>,
    /// Memory statistics for the current tab (memory page).
    pub stats: Option<TabMemoryStats>,
    /// Process RSS in bytes (memory page).
    pub rss_bytes: Option<u64>,
    /// HTTP cache usage (memory page).
    pub cache_stats: Option<CacheStats>,
    /// Optional footer note; always HTML-escaped.
    pub suffix: Option<String>,
}

const STYLE: &str = "body{font-family:system-ui,-apple-system,'Segoe UI',sans-serif;margin:0;padding:2rem;background:#fafafa;color:#1f2328;line-height:1.5}main{max-width:52rem;margin:0 auto}h1{font-size:1.75rem;margin:0 0 1rem}h2{font-size:1.15rem;margin:1.75rem 0 .5rem;border-bottom:1px solid #d0d7de;padding-bottom:.25rem}table{border-collapse:collapse;width:100%;font-size:.95rem}th,td{text-align:left;padding:.35rem .75rem;border-bottom:1px solid #e5e7eb;vertical-align:top}th{width:45%;font-weight:600}code{background:#eef1f4;padding:.1rem .3rem;border-radius:3px;font-size:.9em}ul{padding-left:1.25rem}a{color:#0969da;text-decoration:none}a:hover{text-decoration:underline}footer{margin-top:2rem;color:#57606a;font-size:.85rem}.note{color:#57606a;font-size:.9rem}";

/// Render an `about:` URL. Returns `None` for unsupported pages or non-`about`
/// URLs.
pub fn about_page(url: &Url, ctx: &AboutContext) -> Option<ResourceResponse> {
    if !url.scheme().eq_ignore_ascii_case("about") {
        return None;
    }
    let page = url.path().trim_matches('/').to_ascii_lowercase();
    let (title, body) = match page.as_str() {
        "blank" => {
            return Some(html_response(url, String::new()));
        }
        "newtab" => ("New Tab", newtab_body()),
        "settings" => ("Settings", settings_body(ctx)),
        "memory" => ("Memory", memory_body(ctx)),
        _ => return None,
    };
    let suffix = match &ctx.suffix {
        Some(suffix) if !suffix.trim().is_empty() => {
            format!("<footer>{}</footer>", escape_html(suffix))
        }
        _ => String::new(),
    };
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<title>{title}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n<main>\n<h1>{title}</h1>\n{body}\n{suffix}\n</main>\n</body>\n</html>\n"
    );
    Some(html_response(url, html))
}

fn html_response(url: &Url, body: String) -> ResourceResponse {
    ResourceResponse {
        url: url.clone(),
        status: 200,
        headers: vec![(
            "content-type".to_string(),
            "text/html; charset=utf-8".to_string(),
        )],
        content_type: Some("text/html".to_string()),
        charset: Some("utf-8".to_string()),
        body: body.into_bytes(),
        from_cache: false,
        security: SecurityState::Internal,
        is_third_party: false,
        https_fallback: false,
    }
}

fn newtab_body() -> String {
    "<p class=\"note\">Type a URL or search query in the address bar to get started.</p>\n<ul>\n<li><a href=\"about:settings\">Settings</a></li>\n<li><a href=\"about:memory\">Memory report</a></li>\n</ul>".to_string()
}

fn settings_body(ctx: &AboutContext) -> String {
    let default_config;
    let (config, note) = match &ctx.config {
        Some(config) => (config, ""),
        None => {
            default_config = Config::default();
            (
                &default_config,
                "<p class=\"note\">No configuration loaded; showing defaults.</p>",
            )
        }
    };
    let theme = config.general.theme.as_str();
    let js_mode = config.javascript.mode.as_str();
    let mut out = String::new();
    out.push_str(note);

    out.push_str("<h2>General</h2><table>");
    row(&mut out, "Homepage", &config.general.homepage);
    row(
        &mut out,
        "Restore session",
        &config.general.restore_session.to_string(),
    );
    row(&mut out, "Search engine", &config.general.search_engine_url);
    let download_dir = if config.general.download_dir.trim().is_empty() {
        "(OS default)".to_string()
    } else {
        config.general.download_dir.clone()
    };
    row(&mut out, "Download directory", &download_dir);
    row(&mut out, "Theme", theme);
    row(
        &mut out,
        "Load web fonts",
        &config.general.load_web_fonts.to_string(),
    );
    out.push_str("</table>");

    out.push_str("<h2>Memory</h2><table>");
    row(
        &mut out,
        "Soft limit (MiB)",
        &config.memory.soft_limit_mb.to_string(),
    );
    row(
        &mut out,
        "Warm trim after (s)",
        &config.memory.tab_warm_trim_after_secs.to_string(),
    );
    row(
        &mut out,
        "Suspend after (s)",
        &config.memory.tab_suspend_after_secs.to_string(),
    );
    row(
        &mut out,
        "Suspend pinned tabs",
        &config.memory.suspend_pinned_tabs.to_string(),
    );
    row(
        &mut out,
        "HTTP memory cache (MiB)",
        &config.memory.http_memory_cache_mb.to_string(),
    );
    row(
        &mut out,
        "HTTP disk cache (MiB)",
        &config.memory.http_disk_cache_mb.to_string(),
    );
    row(
        &mut out,
        "Image cache (MiB)",
        &config.memory.image_cache_mb.to_string(),
    );
    row(
        &mut out,
        "Glyph cache (MiB)",
        &config.memory.glyph_cache_mb.to_string(),
    );
    row(
        &mut out,
        "Web font cache (MiB)",
        &config.memory.web_font_cache_mb.to_string(),
    );
    out.push_str("</table>");

    out.push_str("<h2>Blocker</h2><table>");
    row(&mut out, "Enabled", &config.blocker.enabled.to_string());
    row(
        &mut out,
        "Cosmetic filtering",
        &config.blocker.cosmetic_filtering.to_string(),
    );
    row(
        &mut out,
        "Block third-party cookies",
        &config.blocker.block_third_party_cookies.to_string(),
    );
    row(
        &mut out,
        "Auto-update (days)",
        &config.blocker.auto_update_days.to_string(),
    );
    row(
        &mut out,
        "Filter list URLs",
        &config.blocker.filter_list_urls.join(", "),
    );
    out.push_str("</table>");

    out.push_str("<h2>JavaScript</h2><table>");
    row(&mut out, "Mode", js_mode);
    let max_heap = if config.javascript.max_heap_mb == 0 {
        "unlimited".to_string()
    } else {
        config.javascript.max_heap_mb.to_string()
    };
    row(&mut out, "Max heap (MiB)", &max_heap);
    row(
        &mut out,
        "Max execution (ms)",
        &config.javascript.max_execution_ms.to_string(),
    );
    out.push_str("</table>");

    out.push_str("<h2>Privacy</h2><table>");
    row(
        &mut out,
        "HTTPS-First",
        &config.privacy.https_first.to_string(),
    );
    row(
        &mut out,
        "HTTPS-First exempts local hosts",
        &config.privacy.https_first_exempt_local.to_string(),
    );
    row(&mut out, "Send DNT", &config.privacy.send_dnt.to_string());
    row(
        &mut out,
        "Clear history on exit",
        &config.privacy.clear_history_on_exit.to_string(),
    );
    out.push_str("</table>");
    out
}

fn memory_body(ctx: &AboutContext) -> String {
    let mut out = String::new();
    match &ctx.stats {
        Some(stats) => {
            out.push_str("<h2>Tab memory</h2><table>");
            row(&mut out, "DOM", &format_bytes(stats.dom_bytes as u64));
            row(&mut out, "Style", &format_bytes(stats.style_bytes as u64));
            row(&mut out, "Layout", &format_bytes(stats.layout_bytes as u64));
            row(
                &mut out,
                "Display list",
                &format_bytes(stats.display_list_bytes as u64),
            );
            row(&mut out, "Images", &format_bytes(stats.image_bytes as u64));
            row(&mut out, "JavaScript", &format_bytes(stats.js_bytes as u64));
            row(&mut out, "Other", &format_bytes(stats.other_bytes as u64));
            row(&mut out, "Frames", &stats.frame_count.to_string());
            row(
                &mut out,
                "Frame metadata",
                &format_bytes(stats.frame_overhead_bytes as u64),
            );
            row(&mut out, "Total", &format_bytes(stats.total_bytes() as u64));
            out.push_str("</table>");
        }
        None => {
            out.push_str("<h2>Tab memory</h2><p class=\"note\">No tab statistics supplied.</p>");
        }
    }

    out.push_str("<h2>Process</h2><table>");
    match ctx.rss_bytes {
        Some(rss) => row(&mut out, "Resident set size (RSS)", &format_bytes(rss)),
        None => {
            row(&mut out, "Resident set size (RSS)", "unavailable");
        }
    }
    out.push_str("</table>");

    out.push_str("<h2>HTTP cache</h2><table>");
    match ctx.cache_stats {
        Some(stats) => {
            row(
                &mut out,
                "Memory cache",
                &format!(
                    "{} ({} entries)",
                    format_bytes(stats.memory_bytes as u64),
                    stats.memory_entries
                ),
            );
            row(
                &mut out,
                "Disk cache",
                &format!(
                    "{} ({} entries)",
                    format_bytes(stats.disk_bytes as u64),
                    stats.disk_entries
                ),
            );
        }
        None => {
            row(&mut out, "HTTP cache", "unavailable");
        }
    }
    out.push_str("</table>");
    out
}

fn row(out: &mut String, key: &str, value: &str) {
    out.push_str("<tr><th>");
    out.push_str(&escape_html(key));
    out.push_str("</th><td>");
    out.push_str(&escape_html(value));
    out.push_str("</td></tr>");
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MiB ({} bytes)", bytes as f64 / MIB, bytes)
    } else if bytes as f64 >= KIB {
        format!("{:.1} KiB ({} bytes)", bytes as f64 / KIB, bytes)
    } else {
        format!("{bytes} bytes")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn blank_page_is_empty() {
        let response = about_page(&url("about:blank"), &AboutContext::default()).unwrap();
        assert_eq!(response.status, 200);
        assert!(response.body.is_empty());
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
        assert_eq!(response.security, SecurityState::Internal);
    }

    #[test]
    fn newtab_is_self_contained() {
        let response = about_page(&url("about:newtab"), &AboutContext::default()).unwrap();
        let html = String::from_utf8(response.body).unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("charset=\"utf-8\""));
        assert!(html.contains("about:settings"));
        assert!(html.contains("about:memory"));
        assert!(!html.contains("<script"));
    }

    #[test]
    fn settings_renders_config_and_escapes() {
        let mut config = Config::default();
        config.general.homepage = "about:newtab\"><script>alert(1)</script>".to_string();
        config.memory.http_memory_cache_mb = 42;
        let ctx = AboutContext {
            config: Some(config),
            ..AboutContext::default()
        };
        let response = about_page(&url("about:settings"), &ctx).unwrap();
        let html = String::from_utf8(response.body).unwrap();
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("42"));
        assert!(html.contains("&quot;&gt;&lt;script&gt;"));
        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(!html.contains("No configuration loaded"));
    }

    #[test]
    fn memory_renders_stats_rss_and_cache() {
        let ctx = AboutContext {
            config: None,
            stats: Some(TabMemoryStats {
                dom_bytes: 1024,
                style_bytes: 2048,
                layout_bytes: 4096,
                display_list_bytes: 512,
                image_bytes: 0,
                js_bytes: 0,
                other_bytes: 10,
                frame_count: 2,
                frame_overhead_bytes: 4096,
            }),
            rss_bytes: Some(64 * 1024 * 1024),
            cache_stats: Some(CacheStats {
                memory_bytes: 2 * 1024 * 1024,
                memory_entries: 3,
                disk_bytes: 5 * 1024 * 1024,
                disk_entries: 7,
            }),
            suffix: Some("<debug>".to_string()),
        };
        let response = about_page(&url("about:memory"), &ctx).unwrap();
        let html = String::from_utf8(response.body).unwrap();
        assert!(html.contains("DOM"));
        assert!(html.contains("Frames"));
        assert!(html.contains("Frame metadata"));
        assert!(html.contains(">2</td>"));
        assert!(html.contains("4.0 KiB"));
        assert!(html.contains("3 entries"));
        assert!(html.contains("7 entries"));
        assert!(html.contains("64.0 MiB"));
        assert!(html.contains("&lt;debug&gt;"));
    }

    #[test]
    fn unknown_pages_and_other_schemes() {
        assert!(about_page(&url("about:unknown"), &AboutContext::default()).is_none());
        assert!(about_page(&url("https://example.com/"), &AboutContext::default()).is_none());
    }
}
