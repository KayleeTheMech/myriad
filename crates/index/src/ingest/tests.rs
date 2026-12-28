use reqwest::StatusCode;

use common::SearchResponse;

use super::*;
use crate::routes::INGEST_BODY_LIMIT;
use crate::testutil::{page, spawn, spawn_stores, urls};

#[tokio::test]
async fn ingested_page_is_found_with_query_echoed() {
    let node = spawn().await;
    let status = node
        .ingest(
            "/documents",
            &page("https://example.test/a", "zebra crossing"),
        )
        .await;
    assert!(status.is_success(), "{status}");
    let response = node.search("/search", "zebra").await;
    assert_eq!(response.query, "zebra");
    assert_eq!(response.results.len(), 1);
    assert_eq!(response.results[0].url, "https://example.test/a");
    assert_eq!(response.results[0].title, "Title");
    assert_eq!(response.results[0].snippet, "zebra crossing");
}

#[tokio::test]
async fn private_document_never_appears_on_public_route_and_vice_versa() {
    let node = spawn().await;
    node.ingest(
        "/private/documents",
        &page("http://intranet.test/secret", "sharedword privateonly"),
    )
    .await;
    node.ingest(
        "/documents",
        &page("https://example.test/open", "sharedword publiconly"),
    )
    .await;

    for query in ["sharedword", "privateonly", "secret", "intranet"] {
        let urls: Vec<_> = node
            .search("/search", query)
            .await
            .results
            .into_iter()
            .map(|result| result.url)
            .collect();
        assert!(
            !urls.contains(&"http://intranet.test/secret".to_owned()),
            "{query}"
        );
    }
    for query in ["sharedword", "publiconly"] {
        let urls: Vec<_> = node
            .search("/private/search", query)
            .await
            .results
            .into_iter()
            .map(|result| result.url)
            .collect();
        assert!(
            !urls.contains(&"https://example.test/open".to_owned()),
            "{query}"
        );
    }
    assert_eq!(
        node.search("/private/search", "privateonly").await.results[0].url,
        "http://intranet.test/secret"
    );
    assert_eq!(
        node.search("/search", "publiconly").await.results[0].url,
        "https://example.test/open"
    );
}

#[tokio::test]
async fn invalid_url_is_rejected() {
    let node = spawn().await;
    for url in ["not a url", "ftp://example.test/a"] {
        assert_eq!(
            node.ingest("/documents", &page(url, "text")).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            node.ingest("/private/documents", &page(url, "text")).await,
            StatusCode::BAD_REQUEST
        );
    }
}

#[tokio::test]
async fn reingest_under_another_spelling_replaces_the_page() {
    let node = spawn().await;
    node.ingest("/documents", &page("https://example.test/a", "oldword"))
        .await;
    node.ingest(
        "/documents",
        &page("http://EXAMPLE.test/a?utm_source=x", "newword"),
    )
    .await;
    assert!(node.search("/search", "oldword").await.results.is_empty());
    assert_eq!(node.search("/search", "newword").await.results.len(), 1);
}

#[tokio::test]
async fn delete_route_removes_public_pages_and_domains_only() {
    let node = spawn().await;
    for url in [
        "https://news.example.test/1",
        "https://blog.test/2",
        "https://blog.test/3",
    ] {
        node.ingest("/documents", &page(url, "word")).await;
        node.ingest("/private/documents", &page(url, "word")).await;
    }
    let delete = |body: serde_json::Value| {
        node.http
            .post(format!("{}/delete", node.base))
            .json(&body)
            .send()
    };
    let status = delete(serde_json::json!({
        "pages": ["blog.test/2"],
        "domains": ["example.test"]
    }))
    .await
    .unwrap()
    .status();
    assert_eq!(status, StatusCode::NO_CONTENT);
    let urls = |response: SearchResponse| -> Vec<String> {
        response.results.into_iter().map(|r| r.url).collect()
    };
    assert_eq!(
        urls(node.search("/search", "word").await),
        ["https://blog.test/3"]
    );
    assert_eq!(urls(node.search("/private/search", "word").await).len(), 3);
    // Idempotent, and either list may be left out.
    let status = delete(serde_json::json!({ "domains": ["example.test"] }))
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::NO_CONTENT);
    let missing = node
        .http
        .post(format!("{}/private/delete", node.base))
        .json(&serde_json::json!({ "domains": ["blog.test"] }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(missing, StatusCode::NOT_FOUND);
    assert_eq!(urls(node.search("/private/search", "word").await).len(), 3);
}

#[tokio::test]
async fn a_delete_is_visible_at_once_and_commits_the_pending_pages() {
    let (node, public, _private, _) = spawn_stores(100).await;
    node.ingest("/documents", &page("https://a.test/1", "word"))
        .await;
    public.commit_pending().unwrap();
    for url in ["https://b.test/2", "https://c.test/3"] {
        node.ingest("/documents", &page(url, "word")).await;
    }
    assert_eq!(urls(&node, "word").await, ["https://a.test/1"]);
    let status = node
        .http
        .post(format!("{}/delete", node.base))
        .json(&serde_json::json!({ "pages": ["a.test/1", "c.test/3"] }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(urls(&node, "word").await, ["https://b.test/2"]);
}

#[tokio::test]
async fn the_page_count_commits_before_the_timer() {
    let (node, _public, _private, _) = spawn_stores(3).await;
    for i in 1..=2 {
        node.ingest("/documents", &page(&format!("https://a.test/{i}"), "word"))
            .await;
    }
    assert!(urls(&node, "word").await.is_empty());
    node.ingest("/documents", &page("https://a.test/3", "word"))
        .await;
    assert_eq!(urls(&node, "word").await.len(), 3);
}

#[tokio::test]
async fn pages_with_megabytes_of_text_are_ingested_and_larger_bodies_refused() {
    let node = spawn().await;
    // About 1.9 MiB of text, sent twice: almost 4 MiB of JSON, twice axum's default limit.
    let text = "longword ".repeat(220_000);
    for path in ["/documents", "/private/documents"] {
        let status = node.ingest(path, &page("https://big.test/1", &text)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{path}");
    }
    assert_eq!(node.search("/search", "longword").await.results.len(), 1);
    let too_big = "x".repeat(INGEST_BODY_LIMIT / 2);
    assert_eq!(
        node.ingest("/documents", &page("https://big.test/2", &too_big))
            .await,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn a_page_at_the_crawlers_caps_fits_the_ingest_limit() {
    let node = spawn().await;
    // The crawler's caps in JSON bytes: 3.5 MiB per text field, 256 KiB for the title and
    // the description, and a URL of the 2,048 bytes it follows at most.
    let text = "longword ".repeat((3 * 1024 * 1024 + 512 * 1024) / 9);
    let meta = "m".repeat(256 * 1024);
    let mut doc = page(&format!("https://big.test/{}", "p".repeat(2_000)), &text);
    doc.title = meta.clone();
    doc.description = Some(meta);
    assert_eq!(
        node.ingest("/documents", &doc).await,
        StatusCode::NO_CONTENT
    );
}

/// Collects the fields of every event as debug text.
struct Lines(std::sync::Mutex<Vec<String>>);

impl tracing::field::Visit for &Lines {
    fn record_debug(&mut self, _: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.lock().unwrap().push(format!("{value:?}"));
    }
}

impl tracing::Subscriber for &'static Lines {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut &**self);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn a_panicked_write_is_logged_without_its_panic_message() {
    let err = tokio::task::spawn_blocking(|| panic!("panic quoting secretword"))
        .await
        .unwrap_err();
    let lines: &'static Lines = Box::leak(Box::new(Lines(Default::default())));
    let status = tracing::subscriber::with_default(lines, || write_response(Err(err)).status());
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let lines = lines.0.lock().unwrap();
    assert_eq!(*lines, ["index write task panicked"]);
}
