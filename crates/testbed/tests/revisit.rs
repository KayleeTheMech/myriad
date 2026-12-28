//! Continuous crawl with revisits (D0028) on real containers. `make revisit-test` starts
//! node 1 and the mock sites with `MYRIAD_REVISIT_INTERVAL_S=15`, seeded with `blog.test` and its
//! two `/mutable/` pages, and runs this test; it is in no CI target.

mod support;

use std::time::{Duration, Instant};

use common::{PageRecord, SearchResponse};

use support::{MOCK_PORT, client, json, node, search};

/// The first crawl of `blog.test` (at most `MAX_PAGES` fetches) is in the index within this.
const FIRST_CRAWL: Duration = Duration::from_secs(5 * 60);
/// A revisit happens within a few of the 15 s intervals: the crawler asks for due pages at most a
/// minute apart, and a cycle of a few hundred pages takes seconds on the testbed.
const REVISITED: Duration = Duration::from_secs(3 * 60);
/// A word no generated page contains, put on `/mutable/1` before its revisit.
const CHANGED_WORD: &str = "revisitmarker4c2e9a";

fn mutable(number: u32) -> String {
    format!("http://blog.test:{MOCK_PORT}/mutable/{number}")
}

/// The public index's pages (`GET /pages`, oldest first, at most 1,000).
async fn pages() -> Vec<PageRecord> {
    json(client().get(format!("{}/pages?limit=1000", node(1).index()))).await
}

async fn record(url: &str) -> Option<PageRecord> {
    pages().await.into_iter().find(|record| record.url == url)
}

/// Polls `done` every second until it holds; fails naming `what` after `limit`.
async fn until<F: Future<Output = bool>>(what: &str, limit: Duration, done: impl Fn() -> F) {
    let start = Instant::now();
    while !done().await {
        assert!(start.elapsed() < limit, "{what} not within {limit:?}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Changes (`PUT`, with `text`) or takes away (`DELETE`) a mutable page on the mock sites.
async fn control(method: reqwest::Method, number: u32, text: &str) {
    let response = client()
        .request(
            method,
            format!("http://127.0.0.1:{MOCK_PORT}/mutable/{number}"),
        )
        .header(reqwest::header::HOST, format!("blog.test:{MOCK_PORT}"))
        .body(text.to_owned())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204, "{response:?}");
}

#[tokio::test]
#[ignore = "needs the node: make revisit-test"]
async fn revisits_refresh_pages_reingest_a_changed_one_and_delete_a_gone_one() {
    let node = node(1);
    until("both mutable pages indexed", FIRST_CRAWL, || async {
        let pages = pages().await;
        [mutable(1), mutable(2)]
            .iter()
            .all(|url| pages.iter().any(|record| record.url == *url))
    })
    .await;
    until("the next revisit in /status", REVISITED, || async {
        node.status().await.is_some_and(|status| {
            status.public.revisiting
                && !status.public.finished
                && status.public.next_revisit_at.is_some()
        })
    })
    .await;
    let root = format!("http://blog.test:{MOCK_PORT}/");
    let root_before = record(&root).await.expect("the seed is indexed").crawled_at;
    let changed_before = record(&mutable(1)).await.unwrap().crawled_at;

    control(reqwest::Method::PUT, 1, &format!("Changed: {CHANGED_WORD}")).await;
    control(reqwest::Method::DELETE, 2, "").await;

    // An unchanged page is fetched again too: its `crawled_at` moves forward.
    until("the seed revisited", REVISITED, || async {
        record(&root)
            .await
            .is_some_and(|page| page.crawled_at > root_before)
    })
    .await;
    // A revisit under way when the page changed may ingest the old text; the next takes the new.
    until("the changed page re-ingested", REVISITED, || async {
        let response: SearchResponse = json(search(&node.index(), "/search", CHANGED_WORD)).await;
        response
            .results
            .iter()
            .any(|result| result.url == mutable(1))
    })
    .await;
    assert!(record(&mutable(1)).await.unwrap().crawled_at > changed_before);
    until("the gone page deleted", REVISITED, || async {
        record(&mutable(2)).await.is_none()
    })
    .await;
    let status = node.status().await.unwrap();
    assert!(status.public.revisiting && !status.public.finished);
}
