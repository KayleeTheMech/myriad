//! The sampled Wikipedia pages of `make testbed-data`, extracted as the crawler ingests them, for
//! the index's known-item measurement (`make search-quality`, `index/src/quality.rs`). Ignored:
//! it needs the data. Writes `<lang>.jsonl` to `MYRIAD_SEARCH_CORPUS` (default
//! `target/search-corpus`), one `{"query": <article title>, "document": <IngestDocument>}` a line.

use std::io::Write as _;
use std::path::PathBuf;

use url::Url;

use common::IngestDocument;

use crate::extract;

const LANGS: [&str; 3] = ["en", "de", "fr"];

fn workspace() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn dir(var: &str, default: &str) -> PathBuf {
    std::env::var_os(var).map_or_else(|| workspace().join(default), PathBuf::from)
}

/// The testbed's `wiki_sample::encode_path`: everything but unreserved characters and `/`.
fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[test]
#[ignore = "needs `make testbed-data`; run by `make search-quality`"]
fn write_the_wikipedia_corpus() {
    let data = dir("MYRIAD_TESTBED_DATA", "testbed-data").join("wikipedia");
    let out = dir("MYRIAD_SEARCH_CORPUS", "target/search-corpus");
    std::fs::create_dir_all(&out).unwrap();
    for lang in LANGS {
        let index = data.join(lang).join("index.json");
        let index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&index).unwrap_or_else(|err| {
                panic!("{}: {err} (run make testbed-data)", index.display())
            }))
            .unwrap();
        let mut file = std::io::BufWriter::new(
            std::fs::File::create(out.join(format!("{lang}.jsonl"))).unwrap(),
        );
        let mut written = 0;
        for article in index["articles"].as_array().unwrap() {
            let text = |key: &str| article[key].as_str().unwrap().to_owned();
            let html = std::fs::read(data.join(lang).join("pages").join(text("file"))).unwrap();
            let html = String::from_utf8_lossy(&html);
            let url = Url::parse(&format!(
                "http://{lang}.wikipedia.test:29900/wiki/{}",
                encode_path(&text("path"))
            ))
            .unwrap();
            let (page, _) = extract::extract(&html, &url, &[], 512);
            let document = IngestDocument {
                url: url.to_string(),
                title: page.title,
                text: page.text,
                snippet_text: page.snippet_text,
                description: page.description,
                language: page.language,
                max_snippet_chars: page.directives.max_snippet_chars,
                crawled_at: 0,
                etag: None,
                last_modified: None,
                links: page.out_links,
            };
            let line = serde_json::json!({ "query": text("title"), "document": document });
            writeln!(file, "{line}").unwrap();
            written += 1;
        }
        file.flush().unwrap();
        eprintln!("{lang}: {written} pages written to {}", out.display());
    }
}
