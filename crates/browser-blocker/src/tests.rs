#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Unit tests for the blocker engine.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use browser_common::{MemoryUsage, ResourceType, Url};

use crate::{
    BUILTIN_RULES, BlockDecision, BlockerEngine, BlockerError, ContentBlocker, INDEX_MAGIC,
    INDEX_VERSION, RequestContext, RuleId, parse_rules, registrable_domain,
};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn url(raw: &str) -> Url {
    Url::parse(raw).unwrap()
}

fn engine(text: &str) -> BlockerEngine {
    BlockerEngine::from_rules_text(text).unwrap()
}

fn check(
    engine: &BlockerEngine,
    target: &str,
    source: &str,
    resource_type: ResourceType,
) -> BlockDecision {
    let target_url = url(target);
    let source_url = url(source);
    engine.check_request(&RequestContext {
        url: &target_url,
        source_url: &source_url,
        resource_type,
    })
}

fn is_blocked(
    engine: &BlockerEngine,
    target: &str,
    source: &str,
    resource_type: ResourceType,
) -> bool {
    matches!(
        check(engine, target, source, resource_type),
        BlockDecision::Block { .. }
    )
}

fn temp_path(label: &str) -> PathBuf {
    let counter = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "browser-blocker-test-{}-{label}-{counter}.bin",
        std::process::id()
    ))
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn empty_engine_allows_all_and_trait_object_works() {
    assert_send_sync::<BlockerEngine>();
    let empty = BlockerEngine::new();
    assert_eq!(empty.rule_count(), 0);
    assert_eq!(
        check(
            &empty,
            "https://doubleclick.net/ad.js",
            "https://example.com/",
            ResourceType::Script
        ),
        BlockDecision::Allow
    );
    let default_engine = BlockerEngine::default();
    assert_eq!(default_engine.rule_count(), 0);
    assert!(
        default_engine
            .cosmetic_selectors_for("example.com")
            .is_empty()
    );
    assert_eq!(default_engine.cosmetic_css_for("example.com"), "");

    let mut boxed: Box<dyn ContentBlocker> = Box::new(BlockerEngine::with_builtin_rules());
    let target = url("https://doubleclick.net/ad.js");
    let source = url("https://example.com/");
    let ctx = RequestContext {
        url: &target,
        source_url: &source,
        resource_type: ResourceType::Script,
    };
    assert!(matches!(
        boxed.check_request(&ctx),
        BlockDecision::Block { .. }
    ));
    boxed.set_host_allowlisted("doubleclick.net", true);
    assert_eq!(boxed.check_request(&ctx), BlockDecision::Allow);
    boxed.set_host_allowlisted("example.com", true);
    assert!(boxed.cosmetic_selectors_for("example.com").is_empty());
}

#[test]
fn domain_anchor_matches_host_and_subdomains() {
    let engine = engine("||doubleclick.net^\n||example.com^\n");
    for target in [
        "https://doubleclick.net/ad.js",
        "http://doubleclick.net/",
        "https://sub.doubleclick.net/x",
        "https://a.b.doubleclick.net:8443/path?q=1#frag",
        "https://doubleclick.net",
    ] {
        assert!(
            is_blocked(&engine, target, "https://site.test/", ResourceType::Script),
            "expected block: {target}"
        );
    }
    for target in [
        "https://notdoubleclick.net/",
        "https://doubleclick.net.evil.test/",
        "https://other.test/?u=https://doubleclick.net/",
        "about:blank",
    ] {
        assert!(
            !is_blocked(&engine, target, "https://site.test/", ResourceType::Script),
            "expected allow: {target}"
        );
    }
    assert!(is_blocked(
        &engine,
        "https://sub.example.com/",
        "https://site.test/",
        ResourceType::Document
    ));
    // Host ending in the domain text without a dot boundary is not a subdomain.
    assert!(!is_blocked(
        &engine,
        "https://badexample.com/",
        "https://site.test/",
        ResourceType::Document
    ));
}

#[test]
fn path_patterns_wildcards_separators_and_anchors() {
    let engine = engine(
        "/ads/banner_*.js\n||site.test/ads^\n|https://cdn.test/start.js\ntracker.js|\n|https://exact.test/|\n*/wild/*\n",
    );
    let source = "https://page.test/";

    assert!(is_blocked(
        &engine,
        "https://cdn.test/ads/banner_1.js",
        source,
        ResourceType::Script
    ));
    assert!(is_blocked(
        &engine,
        "https://cdn.test/foo/ads/banner_a/b.js",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://cdn.test/ads/banner.js",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://cdn.test/ads/banner_1.png",
        source,
        ResourceType::Image
    ));

    assert!(is_blocked(
        &engine,
        "https://site.test/ads/",
        source,
        ResourceType::Script
    ));
    assert!(is_blocked(
        &engine,
        "https://sub.site.test/ads?x=1",
        source,
        ResourceType::Script
    ));
    assert!(is_blocked(
        &engine,
        "https://site.test/ads",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://site.test/adserver",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://site.test/ads.js",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://site.test/ads-1",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://site.test/ads_x",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://site.test/ads%20x",
        source,
        ResourceType::Script
    ));

    assert!(is_blocked(
        &engine,
        "https://cdn.test/start.js?v=2",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://other.test/?u=https://cdn.test/start.js",
        source,
        ResourceType::Script
    ));

    assert!(is_blocked(
        &engine,
        "https://cdn.test/tracker.js",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://cdn.test/tracker.js?x=1",
        source,
        ResourceType::Script
    ));

    assert!(is_blocked(
        &engine,
        "https://exact.test/",
        source,
        ResourceType::Document
    ));
    assert!(!is_blocked(
        &engine,
        "https://exact.test/x",
        source,
        ResourceType::Document
    ));

    assert!(is_blocked(
        &engine,
        "https://x.test/a/wild/b",
        source,
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://x.test/a/mild/b",
        source,
        ResourceType::Script
    ));
}

#[test]
fn separators_cover_end_of_url_and_punctuation() {
    let engine = engine("||media.test^file^");
    // Pattern: media.test, separator, file, separator/end.
    assert!(is_blocked(
        &engine,
        "https://media.test/file",
        "https://page.test/",
        ResourceType::Other
    ));
    assert!(is_blocked(
        &engine,
        "https://media.test/file/",
        "https://page.test/",
        ResourceType::Other
    ));
    assert!(!is_blocked(
        &engine,
        "https://media.test:8080/file/",
        "https://page.test/",
        ResourceType::Other
    ));
    assert!(!is_blocked(
        &engine,
        "https://media.test/file.",
        "https://page.test/",
        ResourceType::Other
    ));
    assert!(!is_blocked(
        &engine,
        "https://media.test/file_name",
        "https://page.test/",
        ResourceType::Other
    ));
    assert!(!is_blocked(
        &engine,
        "https://media.test/file-name",
        "https://page.test/",
        ResourceType::Other
    ));
    assert!(!is_blocked(
        &engine,
        "https://media.test/file.ext",
        "https://page.test/",
        ResourceType::Other
    ));
}

#[test]
fn first_and_third_party_options() {
    let third = engine("||tracker.test^$third-party\n");
    assert!(is_blocked(
        &third,
        "https://tracker.test/t.js",
        "https://news.example/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &third,
        "https://tracker.test/t.js",
        "https://tracker.test/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &third,
        "https://tracker.test/t.js",
        "https://sub.tracker.test/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &third,
        "https://tracker.test/t.js",
        "about:blank",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &third,
        "https://tracker.test/t.js",
        "file:///tmp/page.html",
        ResourceType::Script
    ));

    let first = engine("||tracker.test^$~third-party\n");
    assert!(!is_blocked(
        &first,
        "https://tracker.test/t.js",
        "https://news.example/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &first,
        "https://tracker.test/t.js",
        "https://www.tracker.test/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &first,
        "https://tracker.test/t.js",
        "about:blank",
        ResourceType::Script
    ));

    // Multi-label public suffix registrable domains.
    let tld = engine("||example.co.uk^$third-party\n||example.co.jp^$third-party\n");
    assert!(!is_blocked(
        &tld,
        "https://cdn.example.co.uk/t.js",
        "https://www.example.co.uk/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &tld,
        "https://cdn.example.co.uk/t.js",
        "https://www.other.co.uk/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &tld,
        "https://cdn.example.co.jp/t.js",
        "https://www.other.co.jp/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &tld,
        "https://cdn.example.co.jp/t.js",
        "https://www.example.co.jp/",
        ResourceType::Script
    ));

    // IP hosts compare the full literal.
    let ip_third = engine("||127.0.0.2^$third-party\n");
    assert!(!is_blocked(
        &ip_third,
        "http://127.0.0.2/x",
        "http://127.0.0.2/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &ip_third,
        "http://127.0.0.2/x",
        "http://127.0.0.1/",
        ResourceType::Script
    ));
}

#[test]
fn resource_type_options_and_negations() {
    let engine = engine(
        "/res$script\n/img$image\n/multi$script,image\n/notscript$~script\n/xhr$xmlhttprequest\n/doc$document\n/subdoc$subdocument\n/font$font\n/media$media\n/other$other\n||combo.test^$~third-party,~image\n",
    );
    let source = "https://site.test/";
    let target = |path: &str| format!("https://site.test{path}");

    let blocked_types = |path: &str| -> Vec<ResourceType> {
        [
            ResourceType::Document,
            ResourceType::Frame,
            ResourceType::Stylesheet,
            ResourceType::Script,
            ResourceType::Image,
            ResourceType::Font,
            ResourceType::Xhr,
            ResourceType::Other,
        ]
        .into_iter()
        .filter(|resource_type| is_blocked(&engine, &target(path), source, *resource_type))
        .collect()
    };

    assert_eq!(blocked_types("/res"), vec![ResourceType::Script]);
    assert_eq!(blocked_types("/img"), vec![ResourceType::Image]);
    assert_eq!(
        blocked_types("/multi"),
        vec![ResourceType::Script, ResourceType::Image]
    );
    assert_eq!(
        blocked_types("/notscript"),
        vec![
            ResourceType::Document,
            ResourceType::Frame,
            ResourceType::Stylesheet,
            ResourceType::Image,
            ResourceType::Font,
            ResourceType::Xhr,
            ResourceType::Other
        ]
    );
    assert_eq!(blocked_types("/xhr"), vec![ResourceType::Xhr]);
    // Frame documents share the `$document` / `$subdocument` type bits.
    assert_eq!(
        blocked_types("/doc"),
        vec![ResourceType::Document, ResourceType::Frame]
    );
    assert_eq!(
        blocked_types("/subdoc"),
        vec![ResourceType::Document, ResourceType::Frame]
    );
    assert_eq!(blocked_types("/font"), vec![ResourceType::Font]);
    assert_eq!(blocked_types("/media"), vec![ResourceType::Other]);
    assert_eq!(blocked_types("/other"), vec![ResourceType::Other]);

    assert!(is_blocked(
        &engine,
        "https://combo.test/x",
        "https://combo.test/",
        ResourceType::Document
    ));
    assert!(is_blocked(
        &engine,
        "https://combo.test/x",
        "https://combo.test/",
        ResourceType::Frame
    ));
    assert!(!is_blocked(
        &engine,
        "https://combo.test/x",
        "https://combo.test/",
        ResourceType::Image
    ));
    assert!(!is_blocked(
        &engine,
        "https://combo.test/x",
        "https://other.test/",
        ResourceType::Document
    ));
}

#[test]
fn domain_option_include_and_exclude() {
    let engine = engine(
        "||ads.test^$domain=example.com|~sub.example.com\n||stats.test^$domain=~safe.example|~excluded.test\n",
    );
    assert!(is_blocked(
        &engine,
        "https://ads.test/a",
        "https://example.com/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &engine,
        "https://ads.test/a",
        "https://www.example.com/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://ads.test/a",
        "https://sub.example.com/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://ads.test/a",
        "https://other.com/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://ads.test/a",
        "about:blank",
        ResourceType::Script
    ));

    assert!(!is_blocked(
        &engine,
        "https://stats.test/a",
        "https://safe.example/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://stats.test/a",
        "https://sub.safe.example/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &engine,
        "https://stats.test/a",
        "https://excluded.test/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &engine,
        "https://stats.test/a",
        "https://anywhere.test/",
        ResourceType::Script
    ));
}

#[test]
fn unsupported_and_invalid_options_are_skipped_safely() {
    let engine = engine(
        "||skip1.test^$popup\n||skip2.test^$domain=\n||skip3.test^$domain=bad/dom\n||keep.test^$important\n||neg.test^$~unknown\n||ok.test^$domain=good.test,$weird\n",
    );
    let source = "https://good.test/";
    for target in [
        "https://skip1.test/",
        "https://skip2.test/",
        "https://skip3.test/",
        "https://ok.test/",
    ] {
        assert!(
            !is_blocked(&engine, target, source, ResourceType::Script),
            "expected skipped/allow: {target}"
        );
    }
    assert!(is_blocked(
        &engine,
        "https://keep.test/",
        source,
        ResourceType::Script
    ));
    assert!(is_blocked(
        &engine,
        "https://neg.test/",
        source,
        ResourceType::Script
    ));
    assert!(is_blocked(
        &engine,
        "https://keep.test/",
        "https://good.test/",
        ResourceType::Document
    ));
}

#[test]
fn exceptions_override_blocks_regardless_of_order() {
    let block_first = engine("||example.com^\n@@||example.com/safe.js\n");
    let exception_first = engine("@@||example.com/safe.js\n||example.com^\n");
    for engine in [&block_first, &exception_first] {
        assert_eq!(
            check(
                engine,
                "https://example.com/safe.js",
                "https://source.test/",
                ResourceType::Script
            ),
            BlockDecision::Allow
        );
        assert!(matches!(
            check(
                engine,
                "https://example.com/other.js",
                "https://source.test/",
                ResourceType::Script
            ),
            BlockDecision::Block { rule_id: RuleId(0) }
        ));
    }

    let scoped = engine("||cdn.test^\n@@||cdn.test^$domain=partner.com\n@@||cdn.test^$script\n");
    // Script from cdn.test is always allowed by the script exception.
    assert!(!is_blocked(
        &scoped,
        "https://cdn.test/app.js",
        "https://other.test/",
        ResourceType::Script
    ));
    // Image from cdn.test is allowed only on partner.com (and subdomains).
    assert!(!is_blocked(
        &scoped,
        "https://cdn.test/pixel.gif",
        "https://www.partner.com/",
        ResourceType::Image
    ));
    assert!(is_blocked(
        &scoped,
        "https://cdn.test/pixel.gif",
        "https://other.test/",
        ResourceType::Image
    ));
}

#[test]
fn host_block_returns_matching_rule_id() {
    let engine = engine("/first$script\n||second.test^\n||third.test^\n");
    assert_eq!(
        check(
            &engine,
            "https://third.test/x",
            "https://page.test/",
            ResourceType::Document
        ),
        BlockDecision::Block { rule_id: RuleId(2) }
    );
    assert_eq!(
        check(
            &engine,
            "https://page.test/first?x=1",
            "https://page.test/",
            ResourceType::Script
        ),
        BlockDecision::Block { rule_id: RuleId(0) }
    );
}

#[test]
fn allowlist_disables_blocking_and_cosmetics_including_subdomains() {
    let mut engine = engine("||example.com^\n||doubleclick.net^\n##.ad-banner\n");
    engine.set_host_allowlisted("Example.COM.", true);
    assert!(engine.is_allowlisted("example.com"));
    assert!(engine.is_allowlisted("sub.example.com"));
    assert!(engine.is_allowlisted("deep.sub.example.com"));
    assert!(engine.is_allowlisted("example.com:8080"));
    assert!(!engine.is_allowlisted("notexample.com"));
    assert!(!engine.is_allowlisted("example.com.evil.test"));
    assert!(engine.cosmetic_selectors_for("sub.example.com").is_empty());
    assert_eq!(engine.cosmetic_css_for("sub.example.com"), "");

    // Target host allowlisted.
    assert!(!is_blocked(
        &engine,
        "https://sub.example.com/x",
        "https://page.test/",
        ResourceType::Script
    ));
    // Source host allowlisted disables blocking for trackers on that page.
    assert!(!is_blocked(
        &engine,
        "https://doubleclick.net/ad.js",
        "https://sub.example.com/",
        ResourceType::Script
    ));
    // Other sites remain blocked.
    assert!(is_blocked(
        &engine,
        "https://doubleclick.net/ad.js",
        "https://other.test/",
        ResourceType::Script
    ));
    assert!(!engine.cosmetic_selectors_for("other.test").is_empty());

    engine.set_host_allowlisted("example.com", false);
    assert!(!engine.is_allowlisted("example.com"));
    assert!(!engine.is_allowlisted("sub.example.com"));
    assert!(is_blocked(
        &engine,
        "https://sub.example.com/x",
        "https://page.test/",
        ResourceType::Script
    ));
    assert!(!engine.cosmetic_selectors_for("sub.example.com").is_empty());
}

#[test]
fn cosmetic_generic_domain_exclusions_and_exceptions() {
    let engine = engine(
        "##.ad-banner\n##.ad-slot\n##.generic-only\nexample.com##.promo\nexample.com,foo.com##.shared\nexample.com,~sub.example.com##.excluded\n~special.test##.not-special\nsub.example.com##.only-sub\nexample.com#@#.promo\n#@#.generic-only\nfoo.com#@#.shared\nexample.com#@#.ad-slot\n##div > .ad\n",
    );

    let example = engine.cosmetic_selectors_for("example.com");
    assert_eq!(
        example,
        vec![
            ".ad-banner",
            "div > .ad",
            ".not-special",
            ".shared",
            ".excluded"
        ]
    );
    assert!(!example.contains(&".generic-only"));
    assert!(!example.contains(&".promo"));
    assert!(!example.contains(&".ad-slot"));

    let sub = engine.cosmetic_selectors_for("sub.example.com");
    assert!(sub.contains(&".ad-banner"));
    assert!(sub.contains(&".not-special"));
    assert!(sub.contains(&".shared"));
    assert!(sub.contains(&".only-sub"));
    assert!(!sub.contains(&".excluded"));
    assert!(!sub.contains(&".promo"));
    assert!(!sub.contains(&".ad-slot"));

    let foo = engine.cosmetic_selectors_for("www.foo.com");
    assert!(foo.contains(&".ad-banner"));
    assert!(!foo.contains(&".shared"));
    assert!(!foo.contains(&".excluded"));

    let special = engine.cosmetic_selectors_for("sub.special.test");
    assert!(special.contains(&".ad-banner"));
    assert!(!special.contains(&".not-special"));
    assert!(!special.contains(&".promo"));

    assert_eq!(
        engine.cosmetic_css_for("example.com"),
        ".ad-banner, div > .ad, .not-special, .shared, .excluded { display: none !important; }"
    );
    let mut allowlisted = engine.clone();
    allowlisted.set_host_allowlisted("example.com", true);
    assert_eq!(allowlisted.cosmetic_css_for("example.com"), "");
}

#[test]
fn unsafe_or_invalid_cosmetic_selectors_are_rejected() {
    let engine = engine(
        "##.valid\n##.bad{color:red}\n##.bad2;}\n##@import url(x)\n##\n##.ok > .child\n##[id^=\"google_ads\"]\nexample.com#@#.valid\n",
    );
    assert_eq!(engine.rule_count(), 4);
    let selectors = engine.cosmetic_selectors_for("Example.COM");
    assert_eq!(selectors, vec![".ok > .child", "[id^=\"google_ads\"]"]);
    assert_eq!(
        engine.cosmetic_css_for("example.com"),
        ".ok > .child, [id^=\"google_ads\"] { display: none !important; }"
    );
}

#[test]
fn comments_headers_and_invalid_lines_are_ignored() {
    let text = "! comment\n[Adblock Plus 2.0]\n\n||ads.test^\n/banner/*.js\n@@||ads.test/ok\n##.ad\nexample.com##.promo\nexample.com#@#.promo\nbad$unknownoption\n##\n||\n#@#\nexample.com#?#.procedural\n";
    let parsed = parse_rules(text);
    assert_eq!(parsed.domain, vec!["||ads.test^"]);
    assert_eq!(parsed.generic, vec!["/banner/*.js"]);
    assert_eq!(parsed.exceptions, vec!["@@||ads.test/ok"]);
    assert_eq!(parsed.cosmetic, vec!["##.ad", "example.com##.promo"]);
    assert_eq!(parsed.cosmetic_exceptions, vec!["example.com#@#.promo"]);
    assert_eq!(parsed.skipped, 5);
    assert_eq!(parsed.len(), 6);
    assert!(!parsed.is_empty());

    let compiled = engine(text);
    assert_eq!(compiled.rule_count(), 6);
    assert_eq!(compiled.network_rule_count(), 3);
    assert_eq!(compiled.cosmetic_rule_count(), 3);
}

#[test]
fn rule_cap_is_enforced_atomically() {
    assert!(crate::parser::parse_compiled("||a.test^\n||b.test^\n", 1).is_err());
    assert!(crate::parser::parse_compiled("||a.test^\n", 1).is_ok());
    let mut engine = engine("||a.test^\n");
    // A second list with zero remaining capacity only succeeds when empty/invalid.
    let added = engine
        .add_rules_text("! comment\nnot a rule$unknown\n")
        .unwrap();
    assert_eq!(added, 0);
    assert_eq!(engine.rule_count(), 1);
}

#[test]
fn builtin_rules_block_ads_and_allow_regular_sites() {
    let builtin = BlockerEngine::with_builtin_rules();
    let parsed = parse_rules(BUILTIN_RULES);
    assert!(
        (30..=60).contains(&parsed.len()),
        "built-in ruleset should contain 30-60 rules, got {}",
        parsed.len()
    );
    assert_eq!(builtin.rule_count(), parsed.len());
    assert!(builtin.estimated_bytes() < 1024 * 1024);

    for (target, resource_type) in [
        (
            "https://ad.doubleclick.net/ddm/trackclk",
            ResourceType::Script,
        ),
        (
            "https://www.google-analytics.com/analytics.js",
            ResourceType::Script,
        ),
        (
            "https://connect.facebook.net/en_US/sdk.js",
            ResourceType::Script,
        ),
        ("https://cdn.taboola.com/libtrc/x.js", ResourceType::Script),
        (
            "https://pagead.googlesyndication.com/pagead/js/adsbygoogle.js",
            ResourceType::Script,
        ),
        ("https://example.com/banner_ad_1.js", ResourceType::Image),
        ("https://example.com/tracking/pixel", ResourceType::Image),
    ] {
        assert!(
            is_blocked(&builtin, target, "https://example.com/", resource_type),
            "expected built-in block: {target}"
        );
    }

    assert_eq!(
        check(
            &builtin,
            "https://example.com/",
            "https://example.com/",
            ResourceType::Document
        ),
        BlockDecision::Allow
    );
    assert!(!is_blocked(
        &builtin,
        "https://assets.example.com/app.js",
        "https://example.com/",
        ResourceType::Script
    ));

    // Built-in exception: analytics script trusted only on trusted.example.
    assert!(!is_blocked(
        &builtin,
        "https://googletagmanager.com/gtm.js",
        "https://www.trusted.example/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &builtin,
        "https://googletagmanager.com/gtm.js",
        "https://example.com/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &builtin,
        "https://googletagmanager.com/other.js",
        "https://www.trusted.example/",
        ResourceType::Script
    ));

    let example_selectors = builtin.cosmetic_selectors_for("example.com");
    assert!(example_selectors.contains(&".promo"));
    assert!(example_selectors.contains(&".ad-slot"));
    assert!(example_selectors.contains(&".sponsored-box"));
    assert!(example_selectors.contains(&".adsbygoogle"));
    assert!(!example_selectors.contains(&".ad-banner"));

    let news_selectors = builtin.cosmetic_selectors_for("news.example");
    assert!(news_selectors.contains(&".ad-inline"));
    assert!(news_selectors.contains(&".ad-banner"));
}

#[test]
fn save_and_load_index_roundtrip() {
    let mut original = engine(
        "||doubleclick.net^\n/ads/banner_*.js$script,third-party\n||tracked.test^$domain=example.com|~sub.example.com,image\n@@||doubleclick.net/safe.js\n##.ad-banner\nexample.com,~sub.example.com##.promo\nexample.com#@#.promo\n",
    );
    original.set_host_allowlisted("allowed.test", true);
    let path = temp_path("roundtrip");
    original.save_index(&path).unwrap();

    let loaded = BlockerEngine::load_index(&path).unwrap();
    assert_eq!(loaded.rule_count(), original.rule_count());
    assert_eq!(loaded.network_rule_count(), original.network_rule_count());
    assert_eq!(loaded.cosmetic_rule_count(), original.cosmetic_rule_count());
    assert_eq!(
        loaded.is_allowlisted("sub.allowed.test"),
        original.is_allowlisted("sub.allowed.test")
    );

    let cases = [
        (
            "https://doubleclick.net/ad.js",
            "https://site.test/",
            ResourceType::Script,
        ),
        (
            "https://doubleclick.net/safe.js",
            "https://site.test/",
            ResourceType::Script,
        ),
        (
            "https://sub.doubleclick.net/x",
            "https://site.test/",
            ResourceType::Image,
        ),
        (
            "https://example.com/ads/banner_7.js",
            "https://site.test/",
            ResourceType::Script,
        ),
        (
            "https://example.com/ads/banner_7.js",
            "https://site.test/",
            ResourceType::Image,
        ),
        (
            "https://tracked.test/p.gif",
            "https://example.com/",
            ResourceType::Image,
        ),
        (
            "https://tracked.test/p.gif",
            "https://sub.example.com/",
            ResourceType::Image,
        ),
        (
            "https://tracked.test/p.gif",
            "https://other.test/",
            ResourceType::Image,
        ),
        (
            "https://example.com/",
            "https://allowed.test/",
            ResourceType::Document,
        ),
    ];
    for (target, source, resource_type) in cases {
        assert_eq!(
            check(&loaded, target, source, resource_type),
            check(&original, target, source, resource_type),
            "decision mismatch for {target} from {source}"
        );
    }
    assert_eq!(
        loaded.cosmetic_selectors_for("example.com"),
        original.cosmetic_selectors_for("example.com")
    );
    assert_eq!(
        loaded.cosmetic_selectors_for("sub.example.com"),
        original.cosmetic_selectors_for("sub.example.com")
    );
    assert_eq!(
        loaded.cosmetic_css_for("example.com"),
        original.cosmetic_css_for("example.com")
    );
    // Saving the loaded engine again yields identical bytes except allowlist set
    // iteration order (single entry here).
    let path2 = temp_path("roundtrip2");
    loaded.save_index(&path2).unwrap();
    let bytes1 = std::fs::read(&path).unwrap();
    let bytes2 = std::fs::read(&path2).unwrap();
    assert_eq!(bytes1, bytes2);

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(&path2);
}

#[test]
fn corrupt_or_truncated_index_files_return_errors() {
    let engine = engine("||doubleclick.net^\n##.ad\n");
    let path = temp_path("corrupt");
    engine.save_index(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();

    // Header markers.
    assert_eq!(&bytes[0..8], INDEX_MAGIC.as_slice());
    assert_eq!(
        u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
        INDEX_VERSION
    );

    assert!(matches!(
        BlockerEngine::load_index(&temp_path("missing")),
        Err(BlockerError::Io(_))
    ));

    // Empty / garbage / bad magic / bad version / checksum mismatch.
    assert!(BlockerEngine::load_index(&path).is_ok());
    assert!(crate::index::decode_index_bytes(&[]).is_err());
    assert!(crate::index::decode_index_bytes(b"garbage-bytes").is_err());

    let mut bad_magic = bytes.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        crate::index::decode_index_bytes(&bad_magic),
        Err(BlockerError::Format(_))
    ));

    let mut bad_version = bytes.clone();
    bad_version[8] ^= 0xff;
    assert!(matches!(
        crate::index::decode_index_bytes(&bad_version),
        Err(BlockerError::Format(_))
    ));

    let mut bad_checksum = bytes.clone();
    let last = bad_checksum.len() - 1;
    bad_checksum[last] ^= 0xff;
    assert!(matches!(
        crate::index::decode_index_bytes(&bad_checksum),
        Err(BlockerError::Format(_))
    ));

    // Every truncation shorter than the full file must fail cleanly.
    for cut in 0..bytes.len() {
        assert!(
            crate::index::decode_index_bytes(&bytes[..cut]).is_err(),
            "truncated index of {cut} bytes should be rejected"
        );
    }

    // Trailing bytes with a recomputed valid checksum are rejected.
    let mut trailing = bytes.clone();
    trailing.push(0);
    let checksum = crate::index::fnv1a64(&trailing[20..]);
    trailing[12..20].copy_from_slice(&checksum.to_le_bytes());
    assert!(matches!(
        crate::index::decode_index_bytes(&trailing),
        Err(BlockerError::Format(_))
    ));

    // Malicious counts/lengths with valid checksums must not allocate wildly.
    for offset in [20usize, 24usize] {
        let mut malicious = bytes.clone();
        malicious[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let checksum = crate::index::fnv1a64(&malicious[20..]);
        malicious[12..20].copy_from_slice(&checksum.to_le_bytes());
        assert!(
            crate::index::decode_index_bytes(&malicious).is_err(),
            "malicious length at offset {offset} should be rejected"
        );
    }

    // Overwrite the file on disk to exercise load_index error paths.
    std::fs::write(&path, &bad_magic).unwrap();
    assert!(matches!(
        BlockerEngine::load_index(&path),
        Err(BlockerError::Format(_))
    ));
    std::fs::write(&path, b"").unwrap();
    assert!(matches!(
        BlockerEngine::load_index(&path),
        Err(BlockerError::Format(_))
    ));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn registrable_domain_cases() {
    assert_eq!(registrable_domain("www.example.com"), "example.com");
    assert_eq!(registrable_domain("example.com"), "example.com");
    assert_eq!(registrable_domain("Example.COM."), "example.com");
    assert_eq!(registrable_domain("a.b.example.co.uk"), "example.co.uk");
    assert_eq!(registrable_domain("example.org.uk"), "example.org.uk");
    assert_eq!(registrable_domain("www.example.co.jp"), "example.co.jp");
    assert_eq!(registrable_domain("sub.example.ne.jp"), "example.ne.jp");
    assert_eq!(registrable_domain("www.foo.com.au"), "foo.com.au");
    assert_eq!(registrable_domain("www.foo.net.au"), "foo.net.au");
    assert_eq!(registrable_domain("www.foo.com.br"), "foo.com.br");
    assert_eq!(registrable_domain("www.foo.com.cn"), "foo.com.cn");
    assert_eq!(registrable_domain("www.foo.co.kr"), "foo.co.kr");
    assert_eq!(registrable_domain("www.foo.co.in"), "foo.co.in");
    assert_eq!(registrable_domain("co.jp"), "co.jp");
    assert_eq!(registrable_domain("localhost"), "localhost");
    assert_eq!(registrable_domain("127.0.0.1"), "127.0.0.1");
    assert_eq!(registrable_domain("[::1]"), "[::1]");
    assert_eq!(registrable_domain("a.b.c.example"), "c.example");
}

#[test]
fn case_sensitivity_and_match_case_option() {
    let insensitive = engine("||Example.COM/Ads.PHP\n");
    assert!(is_blocked(
        &insensitive,
        "https://example.com/ads.php",
        "https://site.test/",
        ResourceType::Script
    ));
    assert!(is_blocked(
        &insensitive,
        "https://example.com/ADS.PHP",
        "https://site.test/",
        ResourceType::Script
    ));

    let sensitive = engine("||example.com/Ads.PHP$match-case\n");
    assert!(is_blocked(
        &sensitive,
        "https://example.com/Ads.PHP",
        "https://site.test/",
        ResourceType::Script
    ));
    assert!(!is_blocked(
        &sensitive,
        "https://example.com/ads.php",
        "https://site.test/",
        ResourceType::Script
    ));
    // Host part stays case-insensitive because URLs normalize host case.
    assert!(is_blocked(
        &sensitive,
        "https://EXAMPLE.COM/Ads.PHP",
        "https://site.test/",
        ResourceType::Script
    ));
}

#[test]
fn url_with_port_query_and_fragment() {
    let source = "https://source.test/";
    let host_engine = engine("||site.test^\n||params.test^$third-party\n");
    assert!(is_blocked(
        &host_engine,
        "https://site.test:8443/deep/path?q=1#frag",
        source,
        ResourceType::Document
    ));
    assert!(is_blocked(
        &host_engine,
        "https://site.test/path?q=1",
        source,
        ResourceType::Document
    ));
    assert!(is_blocked(
        &host_engine,
        "https://params.test/?a=1#b",
        source,
        ResourceType::Document
    ));
    assert!(!is_blocked(
        &host_engine,
        "https://params.test/?a=1#b",
        "https://params.test/",
        ResourceType::Document
    ));

    let path_engine = engine("/path?q=1\n||frag.test/x#section\n");
    assert!(is_blocked(
        &path_engine,
        "https://site.test/path?q=1",
        source,
        ResourceType::Document
    ));
    assert!(!is_blocked(
        &path_engine,
        "https://site.test/path?q=2",
        source,
        ResourceType::Document
    ));
    assert!(is_blocked(
        &path_engine,
        "https://frag.test/x#section",
        source,
        ResourceType::Document
    ));
    assert!(!is_blocked(
        &path_engine,
        "https://frag.test/x#other",
        source,
        ResourceType::Document
    ));
}

#[test]
fn fifty_thousand_rules_compile_match_within_budget() {
    let mut text = String::with_capacity(4 * 1024 * 1024);
    for i in 0..50_000usize {
        match i % 4 {
            0 => text.push_str(&format!("||ad{i}.tracker.example^\n")),
            1 => text.push_str(&format!("||tracker{i}.example^$third-party\n")),
            2 => text.push_str(&format!("/ads/slot_{i}/banner_*.js$script,image\n")),
            _ => text.push_str(&format!(
                "||cdn{i}.example/ads/{i}/pixel.gif$image,domain=site{i}.example|~safe.site{i}.example\n"
            )),
        }
    }

    let compile_start = Instant::now();
    let engine = BlockerEngine::from_rules_text(&text).unwrap();
    let compile_elapsed = compile_start.elapsed();
    assert_eq!(engine.rule_count(), 50_000);

    let bytes = engine.estimated_bytes();
    assert_eq!(bytes, MemoryUsage::estimated_bytes(&engine));
    assert!(
        bytes < 15 * 1024 * 1024,
        "50k rule engine estimated {} bytes (limit 15 MiB)",
        bytes
    );

    // Build a mix of blocked and allowed requests once, then time repeated checks.
    let mut requests: Vec<(Url, Url, ResourceType)> = Vec::new();
    for i in (0..200usize).step_by(10) {
        requests.push((
            url(&format!("https://ad{i}.tracker.example/banner.js")),
            url("https://news.example/"),
            ResourceType::Script,
        ));
        requests.push((
            url(&format!("https://cdn{i}.example/ads/{i}/pixel.gif")),
            url(&format!("https://site{i}.example/")),
            ResourceType::Image,
        ));
        requests.push((
            url(&format!("https://example.com/ads/slot_{i}/banner_1.js")),
            url("https://news.example/"),
            ResourceType::Script,
        ));
        requests.push((
            url("https://example.com/app.js"),
            url("https://example.com/"),
            ResourceType::Script,
        ));
    }
    assert!(requests.len() >= 40);

    let iterations = 2_000usize;
    let check_start = Instant::now();
    let mut blocked_count = 0usize;
    for iteration in 0..iterations {
        let (target, source, resource_type) = &requests[iteration % requests.len()];
        let decision = engine.check_request(&RequestContext {
            url: target,
            source_url: source,
            resource_type: *resource_type,
        });
        if matches!(decision, BlockDecision::Block { .. }) {
            blocked_count += 1;
        }
    }
    let check_elapsed = check_start.elapsed();
    let avg_ns = check_elapsed.as_nanos() as u64 / iterations as u64;

    assert!(
        blocked_count > 0,
        "synthetic requests should hit block rules"
    );
    assert!(
        blocked_count < iterations,
        "some synthetic requests should be allowed"
    );

    // Generous debug threshold; release target is < 50 µs (see examples/bench.rs).
    let threshold_ns = if cfg!(debug_assertions) {
        500_000
    } else {
        50_000
    };
    eprintln!(
        "50k rules: compile={compile_elapsed:?} estimated_bytes={bytes} avg_check={avg_ns}ns"
    );
    assert!(
        avg_ns < threshold_ns,
        "average check {avg_ns}ns exceeds threshold {threshold_ns}ns"
    );
}
