//! Release benchmark: compile 50k synthetic rules and measure check latency.
//!
//! Run with: `cargo run --release -p browser-blocker --example bench`

use std::time::Instant;

use browser_blocker::{BlockerEngine, RequestContext};
use browser_common::{ResourceType, Url};

const RULE_COUNT: usize = 50_000;
const ITERATIONS: usize = 100_000;

fn main() {
    let mut text = String::with_capacity(4 * 1024 * 1024);
    for i in 0..RULE_COUNT {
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
    let engine = match BlockerEngine::from_rules_text(&text) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("failed to compile rules: {error}");
            return;
        }
    };
    let compile_elapsed = compile_start.elapsed();

    let mut requests: Vec<(Url, Url, ResourceType)> = Vec::new();
    for i in (0..200usize).step_by(10) {
        let pairs = [
            (
                format!("https://ad{i}.tracker.example/banner.js"),
                String::from("https://news.example/"),
                ResourceType::Script,
            ),
            (
                format!("https://cdn{i}.example/ads/{i}/pixel.gif"),
                format!("https://site{i}.example/"),
                ResourceType::Image,
            ),
            (
                format!("https://example.com/ads/slot_{i}/banner_1.js"),
                String::from("https://news.example/"),
                ResourceType::Script,
            ),
            (
                String::from("https://example.com/app.js"),
                String::from("https://example.com/"),
                ResourceType::Script,
            ),
        ];
        for (target, source, resource_type) in pairs {
            let (Ok(target), Ok(source)) = (Url::parse(&target), Url::parse(&source)) else {
                eprintln!("failed to parse benchmark URL");
                return;
            };
            requests.push((target, source, resource_type));
        }
    }

    let mut blocked = 0usize;
    let check_start = Instant::now();
    for iteration in 0..ITERATIONS {
        let (target, source, resource_type) = &requests[iteration % requests.len()];
        let decision = engine.check_request(&RequestContext {
            url: target,
            source_url: source,
            resource_type: *resource_type,
        });
        if matches!(decision, browser_blocker::BlockDecision::Block { .. }) {
            blocked += 1;
        }
    }
    let check_elapsed = check_start.elapsed();
    let avg_ns = check_elapsed.as_nanos() as u64 / ITERATIONS as u64;

    println!("rules={RULE_COUNT} rule_count={}", engine.rule_count());
    println!("compile={compile_elapsed:?}");
    println!("estimated_bytes={}", engine.estimated_bytes());
    println!("avg_check={avg_ns}ns over {ITERATIONS} checks (blocked={blocked})");
}
