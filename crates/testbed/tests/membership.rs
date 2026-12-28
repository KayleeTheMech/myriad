//! Filter membership stored in the index (D0045) on the running nodes. Run by `make feature-test`
//! after `filters`. Node 1 holds `useful` from its own filters service, which sends index-1 the
//! entries after each release (`source: ids`); node 2 holds it through node 1, a high-trust peer
//! whose filters its users vote into (`source: filter`).
//!
//! A page goes into `useful` by its reference set, so no vote and no probation is involved, and
//! the reference set is put back at the end.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use serde_json::json;

use common::{FilterTerms, IndexStats, PageRecord, SearchResponse};
use testbed::mock_sites::ManifestEntry;

use support::taggers::{entries, maintainer, release};
use support::{Host, Node, client, fetched_entries, json, node, path_of};

/// Longest wait for a release to reach an index: the release, the engine's subscription poll
/// (5 s), the index's filter poll (5 s) and the reconcile.
const APPLY_TIMEOUT: Duration = Duration::from_secs(120);

/// `useful` as `node`'s index holds it, if it does; `None` too while the index does not answer.
async fn useful(node: &Node) -> Option<FilterTerms> {
    let response = client()
        .get(format!("{}/stats", node.index()))
        .send()
        .await
        .ok()?;
    let stats: IndexStats = response.error_for_status().ok()?.json().await.ok()?;
    stats
        .filters
        .into_iter()
        .find(|filter| filter.filter == "useful")
}

/// Waits until `check` holds for `useful` on `node`'s index.
async fn until_useful(
    node: &Node,
    what: &str,
    check: impl Fn(&FilterTerms) -> bool,
) -> FilterTerms {
    let start = Instant::now();
    loop {
        if let Some(filter) = useful(node).await.filter(|filter| check(filter)) {
            return filter;
        }
        assert!(
            start.elapsed() < APPLY_TIMEOUT,
            "node {}: {what}; last {:?}",
            node.number,
            useful(node).await
        );
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// The index's record of the page `id`, walking `GET /pages` from the oldest.
async fn record(node: &Node, id: &str) -> PageRecord {
    let mut after: Option<(u64, String)> = None;
    loop {
        let mut url = reqwest::Url::parse(&format!("{}/pages", node.index())).unwrap();
        url.query_pairs_mut()
            .append_pair("crawled_before", &u64::MAX.to_string())
            .append_pair("limit", "1000");
        if let Some((at, last)) = &after {
            url.query_pairs_mut()
                .append_pair("after_crawled_at", &at.to_string())
                .append_pair("after_id", last);
        }
        let page: Vec<PageRecord> = json(client().get(url)).await;
        if let Some(found) = page.iter().find(|record| record.id == id) {
            return found.clone();
        }
        let last = page
            .last()
            .unwrap_or_else(|| panic!("{id} not in the index"));
        after = Some((last.crawled_at, last.id.clone()));
    }
}

/// The public index's answer for `query`, up to 100 results.
async fn index_search(node: &Node, query: &str) -> SearchResponse {
    let mut url = reqwest::Url::parse(&format!("{}/search", node.index())).unwrap();
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("limit", "100");
    json(client().get(url)).await
}

/// Requests served for `path` on `host` so far.
async fn fetches(host: &Host, path: &str) -> usize {
    host.requests()
        .await
        .iter()
        .filter(|request| request["path"].as_str() == Some(path))
        .count()
}

/// Puts `useful`'s reference set to `ids` and releases; the released versions.
async fn reference(ids: &BTreeSet<String>) -> BTreeMap<String, u64> {
    maintainer(
        reqwest::Method::PUT,
        "/filters/useful/reference",
        json!({ "ids": ids }),
    )
    .await;
    release().await
}

/// Checks that in `results` every page `useful` holds comes before every page it does not, as
/// far as their hosts carry no slop penalty, which cancels a favor.
fn favored_first(results: &SearchResponse, held: &BTreeSet<String>) {
    let mut seen_plain = false;
    for result in results.results.iter().filter(|r| !r.slop_host) {
        let id = format!("page:{}", common::canonical_page_id(&result.url).unwrap());
        let domain = format!(
            "domain:{}",
            common::domain_id(
                reqwest::Url::parse(&result.url)
                    .unwrap()
                    .host_str()
                    .unwrap()
            )
            .unwrap_or_default()
        );
        let favored = held.contains(&id) || held.contains(&domain);
        assert!(
            !(favored && seen_plain),
            "{} favored after a page that is not",
            result.url
        );
        seen_plain |= !favored;
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_page_moves_into_and_out_of_a_filter_without_a_fetch_and_the_terms_survive_a_restart() {
    let (one, two) = (node(1), node(2));
    one.finished_status().await;
    let first = until_useful(one, "useful never applied from ids", |filter| {
        filter.applied && filter.source == "ids"
    })
    .await;
    until_useful(two, "useful never applied by filter", |filter| {
        filter.applied && filter.source == "filter"
    })
    .await;

    // A page of node 1's crawl that `useful` holds by neither its page nor its domain id. Any
    // blocked page of a host, even one in hundreds, makes its pages slop-penalized, and after
    // `filters` every host of node 1 has some, so the host's penalty is not a condition.
    let held = entries("useful").await;
    let host = Host::mock("news-a.test");
    let mut chosen: Option<(ManifestEntry, SearchResponse)> = None;
    for entry in fetched_entries(one, &host).await {
        let id = format!("page:{}", entry.canonical_id.trim_start_matches("page:"));
        if held.contains_key(&id) || held.contains_key("domain:news-a.test") {
            continue;
        }
        let found = index_search(one, &entry.title).await;
        if found.results.iter().any(|r| r.url == entry.url) {
            chosen = Some((entry, found));
            break;
        }
    }
    // After `filters` every manifest page the node crawled has a verdict, and pages `useful`
    // holds rank before any other for every query they match, so a page of the test's own stands
    // in: one document with words no other page has, posted to the index, which no host serves
    // and so no fetch can touch.
    if chosen.is_none() {
        let probe = ManifestEntry {
            url: "http://news-a.test:29900/membership-probe".to_owned(),
            canonical_id: "news-a.test:29900/membership-probe".to_owned(),
            host: "news-a.test".to_owned(),
            language: "en".to_owned(),
            slop: false,
            bias: Vec::new(),
            title: "Membershipprobe quartzlantern".to_owned(),
            twin_of: None,
        };
        let text = "Membershipprobe quartzlantern stands alone in this index.".to_owned();
        let document = common::IngestDocument {
            url: probe.url.clone(),
            title: probe.title.clone(),
            snippet_text: text.clone(),
            text,
            description: None,
            language: Some(common::Language::En),
            max_snippet_chars: None,
            crawled_at: 1_761_350_400,
            etag: None,
            last_modified: None,
            links: Vec::new(),
        };
        let response = client()
            .post(format!("{}/documents", one.index()))
            .json(&document)
            .send()
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        support::searchable(one, &probe.title, &probe.url).await;
        let found = index_search(one, &probe.title).await;
        chosen = Some((probe, found));
    }
    let (entry, before) = chosen.expect("a page of news-a.test outside useful");
    let id = common::canonical_page_id(&entry.url).unwrap();
    let path = path_of(&entry.url);
    let snippet = |found: &SearchResponse| {
        found
            .results
            .iter()
            .find(|r| r.url == entry.url)
            .map(|r| r.snippet.clone())
    };
    let record_before = record(one, &id).await;
    let fetched_before = fetches(&host, &path).await;

    // Into the filter.
    let original: BTreeSet<String> = held
        .iter()
        .filter(|(_, source)| source.as_str() == "reference")
        .map(|(id, _)| id.clone())
        .collect();
    let mut with_page = original.clone();
    with_page.insert(format!("page:{id}"));
    let versions = reference(&with_page).await;
    let inside = until_useful(one, "the page never gained the term", |filter| {
        filter.applied && filter.version >= versions["useful"] && filter.pages == first.pages + 1
    })
    .await;
    assert_eq!(inside.source, "ids");
    let after = index_search(one, &entry.title).await;
    let now_held: BTreeSet<String> = entries("useful").await.into_keys().collect();
    assert!(now_held.contains(&format!("page:{id}")));
    favored_first(&after, &now_held);
    assert_eq!(
        snippet(&after),
        snippet(&before),
        "rebuilt from stored fields"
    );
    assert_eq!(
        record(one, &id).await,
        record_before,
        "crawl record unchanged"
    );
    assert_eq!(fetches(&host, &path).await, fetched_before, "no fetch");

    // Out of the filter again.
    let versions = reference(&original).await;
    let outside = until_useful(one, "the page never lost the term", |filter| {
        filter.applied && filter.version >= versions["useful"] && filter.pages == first.pages
    })
    .await;
    assert_eq!(outside.pages, first.pages);
    assert_eq!(
        snippet(&index_search(one, &entry.title).await),
        snippet(&before)
    );
    assert_eq!(fetches(&host, &path).await, fetched_before, "no fetch");

    // A restarted index holds the filter as before, from the entries it kept.
    let (restarted, err) = support::hostile::compose(&["restart", "index-1"]);
    assert!(restarted, "{err}");
    let again = until_useful(one, "useful not applied after the restart", |filter| {
        filter.applied
    })
    .await;
    assert_eq!((again.source.as_str(), again.pages), ("ids", outside.pages));
    // filters-1 releases every 30 s, so a later release may have come in meanwhile.
    assert!(again.version >= outside.version);
}
