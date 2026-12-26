#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use browser_engine::resolve_input;

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "browser-engine-{label}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn missing_name() -> String {
    format!(
        "browser-engine-headless-missing-{}.html",
        std::process::id()
    )
}

#[test]
fn missing_absolute_path_returns_error_without_searching() {
    let temp = TempDir::new("missing-absolute");
    let missing = temp.path().join("does-not-exist.html");
    assert!(!missing.exists());
    let missing_text = missing.to_string_lossy().into_owned();

    let error = resolve_input(&missing_text).unwrap_err();
    assert!(error.contains("not found"), "{error}");
    assert!(error.contains(&missing_text), "{error}");
    assert!(resolve_input(&format!("  {missing_text}  ")).is_err());
}

#[test]
fn missing_path_like_inputs_return_errors() {
    let name = missing_name();
    for input in [
        format!("./{name}"),
        format!("../{name}"),
        format!("~/{name}"),
        format!(".\\{name}"),
        format!("..\\{name}"),
        r"C:\missing\does-not-exist.html".to_string(),
        "C:/missing/does-not-exist.html".to_string(),
        "C:missing.html".to_string(),
        r"\\server\share\does-not-exist.html".to_string(),
        r"\missing\does-not-exist.html".to_string(),
    ] {
        assert!(
            resolve_input(&input).is_err(),
            "path-like input must not become a search: {input}"
        );
    }
}

#[test]
fn existing_directory_path_is_not_treated_as_file_or_search() {
    let error = resolve_input(".").unwrap_err();
    assert!(error.contains("not a file"), "{error}");
}

#[test]
fn free_form_text_still_becomes_a_search_query() {
    let url = resolve_input("rust browser engine").unwrap();
    assert_eq!(url.scheme(), "https");
    assert_eq!(url.host_str(), Some("html.duckduckgo.com"));
    assert_eq!(
        url.query_pairs().into_owned().collect::<Vec<_>>(),
        vec![("q".to_string(), "rust browser engine".to_string())]
    );
}

fn relative_fixture_path() -> Option<String> {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fragments.html");
    let cwd = std::env::current_dir().ok()?;
    fixture
        .strip_prefix(&cwd)
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
}

#[test]
fn existing_file_paths_with_fragments_preserve_the_fragment() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fragments.html");
    let fixture_text = fixture.to_string_lossy().into_owned();
    let url = resolve_input(&format!("{fixture_text}#second")).unwrap();
    assert_eq!(url.scheme(), "file");
    assert_eq!(url.fragment(), Some("second"));
    assert_eq!(
        std::fs::canonicalize(&fixture).unwrap(),
        url.to_file_path().unwrap()
    );

    // Bare relative existing file and `./` relative file with a fragment.
    let relative = relative_fixture_path().expect("fixture should be under cwd");
    let url = resolve_input(&format!("{relative}#second")).unwrap();
    assert_eq!(url.scheme(), "file");
    assert_eq!(url.fragment(), Some("second"));
    assert_eq!(
        std::fs::canonicalize(&fixture).unwrap(),
        url.to_file_path().unwrap()
    );
    let url = resolve_input(&format!("./{relative}#second")).unwrap();
    assert_eq!(url.scheme(), "file");
    assert_eq!(url.fragment(), Some("second"));
}

#[test]
fn missing_path_like_inputs_with_fragments_error_without_searching() {
    let temp = TempDir::new("missing-fragment");
    let missing = temp.path().join("does-not-exist.html");
    let with_fragment = format!("{}#second", missing.to_string_lossy());
    let error = resolve_input(&with_fragment).unwrap_err();
    assert!(error.contains("not found"), "{error}");
    assert!(error.contains("does-not-exist.html"), "{error}");

    let name = missing_name();
    for input in [
        format!("/tmp/{name}#second"),
        format!("./{name}#second"),
        format!("../{name}#second"),
        format!("~/{name}#second"),
    ] {
        assert!(
            resolve_input(&input).is_err(),
            "missing path with fragment must not become a search: {input}"
        );
    }
}

#[test]
fn file_url_fragments_are_preserved() {
    let url = resolve_input("file:///tmp/missing.html#second").unwrap();
    assert_eq!(url.scheme(), "file");
    assert_eq!(url.path(), "/tmp/missing.html");
    assert_eq!(url.fragment(), Some("second"));
    let https = resolve_input("https://example.com/path#frag").unwrap();
    assert_eq!(https.fragment(), Some("frag"));
}

#[test]
fn existing_file_and_url_inputs_keep_working() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("basic.html");
    let fixture_text = fixture.to_string_lossy().into_owned();
    let file_url = resolve_input(&fixture_text).unwrap();
    assert_eq!(file_url.scheme(), "file");
    assert_eq!(
        std::fs::canonicalize(fixture).unwrap(),
        file_url.to_file_path().unwrap()
    );

    assert_eq!(
        resolve_input("about:newtab").unwrap().as_str(),
        "about:newtab"
    );
    assert_eq!(
        resolve_input("localhost:8080").unwrap().as_str(),
        "http://localhost:8080/"
    );
    assert_eq!(
        resolve_input("example.com").unwrap().as_str(),
        "https://example.com/"
    );
    assert_eq!(
        resolve_input("https://example.com/path?q=1")
            .unwrap()
            .as_str(),
        "https://example.com/path?q=1"
    );
    assert_eq!(resolve_input("").unwrap().as_str(), "about:blank");
}
