#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use browser_common::{EngineToUi, TabId};
use browser_engine::PageEngine;
use browser_storage::Config;
use support::{fixture_url, make_engine};

fn assert_non_blank(frame: &browser_common::RenderedFrame, label: &str) {
    assert!(frame.width > 0 && frame.height > 0, "{label}: empty frame");
    assert!(frame.is_valid(), "{label}: invalid frame buffer");
    assert!(frame.pixels.len() >= 4, "{label}: no pixels");
    let background = &frame.pixels[0..4];
    assert!(
        frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel != background),
        "{label}: frame is uniformly background"
    );
}

fn smoke_page(engine: &mut PageEngine, file: &str, needles: &[&str]) {
    let url = fixture_url(file);
    let events = engine.navigate(url.clone(), None);
    assert!(
        events.iter().any(|event| matches!(
            event,
            EngineToUi::LoadFinished { final_url, .. } if final_url == &url
        )),
        "{file}: LoadFinished missing: {events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, EngineToUi::LoadFailed { .. })),
        "{file}: unexpected load failure: {events:?}"
    );
    assert!(
        engine.layout().box_count() > 10,
        "{file}: only {} layout boxes",
        engine.layout().box_count()
    );
    let content = engine.content_size();
    assert!(
        content.width > 0.0 && content.height > 0.0,
        "{file}: content size {content:?}"
    );
    assert!(
        !engine.display_list().is_empty(),
        "{file}: display list is empty"
    );
    let frame = engine.last_frame().expect("last frame");
    assert_non_blank(frame, file);
    let dom = engine.dump_dom();
    assert!(dom.len() > 100, "{file}: tiny DOM dump");
    assert!(dom.contains("<html"), "{file}: DOM dump missing html");
    for needle in needles {
        let matches = engine.layout().find_matches(needle, false);
        assert!(
            !matches.is_empty(),
            "{file}: find_matches({needle:?}) returned no matches"
        );
    }
    let stats = engine.memory_stats();
    assert!(stats.total_bytes() > 0, "{file}: empty memory stats");
    assert_eq!(engine.tab_id(), TabId(1));
}

#[test]
fn static_site_corpus_loads_lays_out_and_finds_text() {
    let cases: &[(&str, &[&str])] = &[
        ("corpus/wikipedia_article.html", &["Rust", "日本語"]),
        ("corpus/mdn_article.html", &["Flexbox", "getElementById"]),
        ("corpus/hn_list.html", &["Hacker News", "Rust"]),
        ("corpus/rust_book.html", &["Ownership", "borrow"]),
        ("corpus/japanese_blog.html", &["ブラウザ", "日本語"]),
    ];
    let mut engine: PageEngine = make_engine(Config::default());
    for (file, needles) in cases {
        smoke_page(&mut engine, file, needles);
    }
}
