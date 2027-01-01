use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{Json, Router, extract::Query, http::StatusCode, routing::get};
use tokio::net::TcpListener;

use common::{SearchResponse, signing};

use super::*;
use crate::peers;
use crate::testutil::*;

type Seen = Arc<Mutex<Vec<HashMap<String, String>>>>;

/// An index answering every search with nothing and recording each search's parameters.
async fn recording_index() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let record = seen.clone();
    let search = move |Query(params): Query<HashMap<String, String>>| async move {
        record.lock().unwrap().push(params);
        Json(SearchResponse::default())
    };
    (
        serve(Router::new().route("/search", get(search))).await,
        seen,
    )
}

fn urls(response: &SearchResponse) -> Vec<&str> {
    response.results.iter().map(|r| r.url.as_str()).collect()
}

#[tokio::test]
async fn a_search_chooses_its_favor_and_disfavor_filters_for_local_and_peer_results() {
    let host = FiltersStub::start().await;
    host.publish("useful", common::Tier::Label, 1, &["page:p.test/3"]);
    host.publish("meh", common::Tier::Label, 1, &["page:p.test/1"]);
    host.publish("slop", common::Tier::Block, 1, &[]);
    let subscriptions = [
        host.entry("useful", "label"),
        host.entry("meh", "favor"),
        host.entry("slop", "block"),
    ]
    .join(",");
    let peer_index = IndexStub::start((1..=3).map(|n| page("p.test", n)).collect()).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let (index, seen) = recording_index().await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_PEERS", &peer.entry("high", true)),
    ])
    .await;
    node.poll().await;
    let (p1, p2, p3) = ("http://p.test/1", "http://p.test/2", "http://p.test/3");

    // Without a choice the peer's order stands and the index gets no choice.
    let plain = node.search("q=x").await;
    assert_eq!(urls(&plain), [p1, p2, p3]);
    // Favor the label filter `useful`, disfavor the favor filter `meh`: 1.5/63 rises above 1/61,
    // 0.3/61 sinks below 1/62.
    let chosen = node.search("q=y&favor=useful&disfavor=meh").await;
    assert_eq!(urls(&chosen), [p3, p2, p1]);
    // The next search without a choice is as before.
    assert_eq!(urls(&node.search("q=z").await), [p1, p2, p3]);
    let seen = seen.lock().unwrap().clone();
    let chosen_params = |n: usize| {
        (
            seen[n].get("favor").map(String::as_str),
            seen[n].get("disfavor").map(String::as_str),
        )
    };
    assert_eq!(chosen_params(0), (None, None));
    assert_eq!(chosen_params(1), (Some("useful"), Some("meh")));
    assert_eq!(chosen_params(2), (None, None));

    // Naming one parameter, even empty, is a choice: nothing favored, nothing disfavored.
    let none = node.search("q=w&favor=").await;
    assert_eq!(urls(&none), [p1, p2, p3]);
    for query in [
        "q=v&favor=unknown",
        "q=v&favor=slop",
        "q=v&favor=useful&disfavor=useful",
        "q=v&disfavor=meh,%20slop",
    ] {
        let response = reqwest::get(format!("{}/search?{query}", node.user))
            .await
            .unwrap();
        assert_eq!(response.status(), 400, "{query}");
    }
    let response = reqwest::get(format!("{}/search?q=v&favor=%20useful%20,meh,", node.user))
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "trimmed and empty names are fine");
}

/// README: favored results come first, and the factors of every filter holding a result
/// multiply; local and peer results alike, with or without a choice.
#[tokio::test]
async fn favored_local_and_peer_results_come_first_and_their_factors_multiply() {
    let host = FiltersStub::start().await;
    let useful = ["page:l.test/3", "page:p.test/2", "page:p.test/3"];
    host.publish("useful", common::Tier::Label, 1, &useful);
    host.publish("credible", common::Tier::Label, 1, &["page:p.test/3"]);
    host.publish("meh", common::Tier::Label, 1, &["page:l.test/1"]);
    host.publish("mine", common::Tier::Label, 1, &["page:l.test/2"]);
    host.index(&[
        ("useful", common::Tier::Label),
        ("credible", common::Tier::Label),
        ("meh", common::Tier::Label),
        ("mine", common::Tier::Label),
    ]);
    let subscriptions = [
        host.entry("useful", "favor"),
        host.entry("credible", "favor"),
        host.entry("meh", "disfavor"),
    ]
    .join(",");
    let peer_index = IndexStub::start((1..=3).map(|n| page("p.test", n)).collect()).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let index = IndexStub::start((1..=3).map(|n| page("l.test", n)).collect()).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_PEERS", &peer.entry("high", true)),
    ])
    .await;
    node.poll().await;
    register_user(&node, "alice", &login_secret()).await;
    let key = signing::encode_key(&host.key.verifying_key());
    let mine = serde_json::json!({
        "user": "alice", "url": format!("{}/filters/mine", host.url), "key": key,
    });
    assert_eq!(node.post("/users/subscriptions", mine).await.status(), 204);
    let (l1, l2, l3) = ("http://l.test/1", "http://l.test/2", "http://l.test/3");
    let (p1, p2, p3) = ("http://p.test/1", "http://p.test/2", "http://p.test/3");

    // The default roles act on local and peer results: favored first (p3 at 2.25/63, p2 at
    // 1.5/62, l3 at 1.5/63), then the rest by score (l1 disfavored to 0.3/61). A user's own
    // filter acts only when chosen.
    let configured = [p3, p2, l3, p1, l2, l1];
    assert_eq!(urls(&node.search("q=x").await), configured);
    let alice = node.search("q=x&user=alice").await;
    assert_eq!(urls(&alice), configured);
    // Favor and disfavor filters show their badges like label filters.
    let labels = |url: &str| {
        let result = alice.results.iter().find(|r| r.url == url).unwrap();
        result.labels.clone()
    };
    assert_eq!(labels(p3), ["useful", "credible"]);
    assert_eq!(labels(l1), ["meh"]);
    assert_eq!(labels(l2), ["mine"]);
    // A choice replaces the default roles for local and peer results alike.
    let chosen = node.search("q=x&user=alice&favor=mine").await;
    assert_eq!(urls(&chosen), [l2, l1, p1, p2, l3, p3]);
}

#[tokio::test]
async fn the_users_search_asks_the_index_for_the_reserve_and_a_peers_search_does_not() {
    let (index, seen) = recording_index().await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index)]).await;
    node.search("q=mine").await;
    let peer = post_federation(
        &node,
        request_body("theirs", peers::unix_now(), &signing::nonce()),
        Some(&random_key()),
    )
    .await;
    assert_eq!(peer.status(), 200);
    let seen = seen.lock().unwrap().clone();
    let local_of = |q: &str| {
        let search = seen.iter().find(|params| params["q"] == q).unwrap();
        search.get("local").cloned()
    };
    assert_eq!(local_of("mine").as_deref(), Some("true"));
    assert_eq!(local_of("theirs"), None);
}

#[tokio::test]
async fn search_echoes_query_with_no_results() {
    let index = IndexStub::start(Vec::new()).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let response: SearchResponse = reqwest::get(format!("{}/search?q=hello%20world", node.user))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response.query, "hello world");
    assert!(response.results.is_empty());
    assert!(response.peers.is_empty());
    assert_eq!(index.other.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn search_returns_index_results_in_rank_order_from_public_route_only() {
    let results = vec![result(2), result(1), result(3)];
    let index = IndexStub::start(results.clone()).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let response: SearchResponse = reqwest::get(format!("{}/search?q=rust", node.user))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response.query, "rust");
    assert_eq!(response.results, results);
    assert_eq!(index.other.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_query_over_the_byte_limit_is_400_and_reaches_neither_index_nor_peers() {
    let index = IndexStub::start(vec![result(1)]).await;
    let peer_index = IndexStub::start(vec![result(2)]).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_PEERS", &peer.entry("high", true)),
    ])
    .await;
    let search = async |query: &str| {
        let mut url = reqwest::Url::parse(&format!("{}/search", node.user)).unwrap();
        url.query_pairs_mut().append_pair("q", query);
        reqwest::get(url).await.unwrap()
    };
    // Multi-byte characters: the limit counts bytes.
    let longest = "ä".repeat(MAX_QUERY_BYTES / 2);
    assert_eq!(search(&longest).await.status(), 200);
    assert_eq!(index.searches.load(Ordering::SeqCst), 1);
    assert_eq!(peer_index.searches.load(Ordering::SeqCst), 1);

    let response = search(&format!("{longest}a")).await;
    assert_eq!(response.status(), 400);
    assert_eq!(
        response.text().await.unwrap(),
        format!("query longer than {MAX_QUERY_BYTES} bytes")
    );
    assert_eq!(index.searches.load(Ordering::SeqCst), 1);
    assert_eq!(peer_index.searches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn search_passes_on_the_local_index_or_fallback_flag() {
    let index = IndexStub::start(vec![result(1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    assert!(!node.search("q=a").await.or_fallback);
    index.or_fallback.store(true, Ordering::SeqCst);
    assert!(node.search("q=a").await.or_fallback);
}

#[tokio::test]
async fn search_returns_20_by_default_and_up_to_100_on_request() {
    let index = IndexStub::start((1..=150).map(result).collect()).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    for (query, expected) in [("q=a", 20), ("q=a&limit=50", 50), ("q=a&limit=500", 100)] {
        assert_eq!(node.search(query).await.results.len(), expected, "{query}");
    }
}

#[tokio::test]
async fn search_without_query_or_with_bad_switch_is_rejected() {
    let node = Node::start(&[("MYRIAD_INDEX_URL", "http://127.0.0.1:1")]).await;
    for path in [
        "/search",
        "/search?q=a&local_only=yes",
        "/search?q=a&low_trust=",
    ] {
        let status = reqwest::get(format!("{}{path}", node.user))
            .await
            .unwrap()
            .status();
        assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{path}");
    }
}

#[tokio::test]
async fn index_errors_are_bad_gateway_without_the_query() {
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unreachable = format!("http://{}", unused.local_addr().unwrap());
    drop(unused);
    let failing = serve(Router::new().route(
        "/search",
        get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
    ))
    .await;

    for index in [unreachable, failing] {
        let node = Node::start(&[("MYRIAD_INDEX_URL", &index)]).await;
        let status = reqwest::get(format!("{}/search?q={SENTINEL}", node.user))
            .await
            .unwrap()
            .status();
        assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);

        let url = reqwest::Url::parse(&index).unwrap().join("search").unwrap();
        let (outcome, err) = query_index(&reqwest::Client::new(), &url, SENTINEL)
            .await
            .unwrap_err();
        assert_eq!(outcome, common::PeerOutcome::Error);
        assert!(!format!("{err} {err:?}").contains(SENTINEL), "{err:?}");
    }
}

/// A busy index (its 503 under the concurrency bound) or a hung one costs the user's search only
/// its local results: the peers' answers come back with the local index marked. With no peer
/// asked there is nothing to show, and the search is 502 as before.
#[tokio::test]
async fn a_busy_or_hung_index_leaves_the_peers_answers_with_the_index_marked() {
    let busy = serve(Router::new().route(
        "/search",
        get(|| async { (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "1")]) }),
    ))
    .await;
    let hung = IndexStub::slow(vec![result(1)], INDEX_TIMEOUT * 3).await;
    let peer_index = IndexStub::start(vec![result(2)]).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    for (index, outcome) in [
        (busy.as_str(), common::PeerOutcome::Error),
        (hung.url.as_str(), common::PeerOutcome::Timeout),
    ] {
        let node = Node::start(&[
            ("MYRIAD_INDEX_URL", index),
            ("MYRIAD_PEERS", &peer.entry("high", true)),
        ])
        .await;
        let response = node.search("q=a").await;
        assert_eq!(response.local_index, Some(outcome), "{index}");
        assert_eq!(urls(&response), [result(2).url.as_str()], "{index}");
        assert_eq!(response.peers[0].outcome, common::PeerOutcome::Answered);
    }

    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &busy),
        ("MYRIAD_PEERS", &peer.entry("high", true)),
    ])
    .await;
    let response = reqwest::get(format!("{}/search?q=a&local_only=true", node.user))
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_GATEWAY);
    assert!(!response.text().await.unwrap().is_empty(), "a reason");
}

#[tokio::test]
async fn a_hung_index_is_bad_gateway_after_the_index_timeout() {
    let index = IndexStub::slow(vec![result(1)], INDEX_TIMEOUT * 3).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let started = Instant::now();
    let status = reqwest::get(format!("{}/search?q=a", node.user))
        .await
        .unwrap()
        .status();
    assert_eq!(status, reqwest::StatusCode::BAD_GATEWAY);
    let elapsed = started.elapsed();
    assert!(
        elapsed >= INDEX_TIMEOUT && elapsed < INDEX_TIMEOUT * 2,
        "{elapsed:?}"
    );
}

#[test]
fn switches_take_checkbox_values_and_node_defaults() {
    assert_eq!(switch(None, true), Some(true));
    assert_eq!(switch(Some("on"), false), Some(true));
    assert_eq!(switch(Some("false"), true), Some(false));
    assert_eq!(switch(Some("1"), false), Some(true));
    assert_eq!(switch(Some("0"), true), Some(false));
    assert_eq!(switch(Some("yes"), true), None);
}

/// Everything any test in this binary logs outside a thread-local subscriber, at every level,
/// `log` records included, lands in the global buffer.
#[tokio::test]
async fn federation_query_appears_in_no_log_output() {
    let capture = Capture::global();

    let crawler = CrawlerStub::start().await;
    crawler.queue(common::VerifyOutcome::Fail);
    let peer_index = IndexStub::start(vec![result(1)]).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let slow_index = IndexStub::slow(vec![result(2)], Duration::from_secs(2)).await;
    let slow = Node::start(&[("MYRIAD_INDEX_URL", &slow_index.url)]).await;
    let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead = format!(
        "http://{} high {}",
        unused.local_addr().unwrap(),
        signing::encode_key(&random_key().verifying_key())
    );
    drop(unused);
    let other = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let mispinned = format!(
        "{} high {}",
        other.federation,
        signing::encode_key(&random_key().verifying_key())
    );
    let peers = [
        peer.entry("high", true),
        slow.entry("low", false),
        dead,
        mispinned,
    ]
    .join(",");
    let local = IndexStub::start(vec![result(3)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_CRAWLER_URL", &crawler.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_PEER_TIMEOUT_MS", "300"),
    ])
    .await;

    let response = node.search(&format!("q={SENTINEL}&low_trust=on")).await;
    assert_eq!(response.peers.len(), 4);
    // The web's second request for the same search is logged apart, so it is not counted twice.
    node.search(&format!("q={SENTINEL}&follow_up=true")).await;
    assert!(capture.text().contains("follow-up of a shown search"));
    // Refused requests at the federation endpoint: stale, replayed.
    let key = random_key();
    let nonce = signing::nonce();
    for sent_at in [
        peers::unix_now() - 300,
        peers::unix_now(),
        peers::unix_now(),
    ] {
        post_federation(&peer, request_body(SENTINEL, sent_at, &nonce), Some(&key)).await;
    }
    let wait = Instant::now();
    while crawler.calls() == 0 && wait.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(crawler.calls(), 1);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let logs = capture.text();
    assert!(logs.contains("search"), "nothing captured: {logs}");
    // At warn, so the default `info` filter shows why each peer did not answer.
    for reason in [
        "request failed",
        "not asked for 30 s",
        "timed out",
        // The mispinned peer refuses the request bound to the wrong key (421).
        "holds another key than the pinned or saved",
    ] {
        assert!(
            logs.lines()
                .any(|line| line.contains(" WARN ") && line.contains(reason)),
            "{reason:?} not logged at warn: {logs}"
        );
    }
    assert!(!logs.contains(SENTINEL), "{logs}");
}

/// The status of `GET /search?{query}` at `node`.
async fn status(node: &Node, query: &str) -> u16 {
    let response = reqwest::get(format!("{}/search?{query}", node.user)).await;
    response.unwrap().status().as_u16()
}

fn numbered(range: std::ops::RangeInclusive<u32>) -> Vec<String> {
    range.map(|n| format!("https://example.test/{n}")).collect()
}

#[tokio::test]
async fn pages_continue_one_merged_ranking_to_the_last_and_are_empty_past_it() {
    let index = IndexStub::start((1..=45).map(result).collect()).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let first = node.search("q=a").await;
    assert_eq!(urls(&first), numbered(1..=20));
    assert_eq!((first.page, first.has_next), (Some(1), true));
    let second = node.search("q=a&page=2").await;
    assert_eq!(urls(&second), numbered(21..=40));
    assert_eq!((second.page, second.has_next), (Some(2), true));
    // The last page holds the rest and has no next; the pages past it are empty.
    let last = node.search("q=a&page=3").await;
    assert_eq!(urls(&last), numbered(41..=45));
    assert_eq!((last.page, last.has_next), (Some(3), false));
    // Past the last result, past the deepest page (5 of 20, 2 of 50, 1 of 100): empty, no next.
    for (query, page) in [
        ("q=a&page=4", 4),
        ("q=a&page=5", 5),
        ("q=a&page=6", 6),
        ("q=a&page=99999", 99999),
        ("q=a&limit=50&page=3", 3),
        ("q=a&limit=100&page=2", 2),
    ] {
        let past = node.search(query).await;
        assert!(past.results.is_empty(), "{query}");
        assert_eq!((past.page, past.has_next), (Some(page), false), "{query}");
        assert_eq!(past.query, "a");
    }
    assert_eq!(index.searches.load(Ordering::SeqCst), 1, "merged once");
    for query in ["q=a&page=0", "q=a&page=x", "q=a&page=-1"] {
        assert_eq!(status(&node, query).await, 400, "{query}");
    }
    let half = node.search("q=a&limit=50").await;
    assert_eq!((half.results.len(), half.has_next), (45, false));
}

#[tokio::test]
async fn the_deepest_page_has_no_next_even_with_more_merged_results() {
    let index = IndexStub::start((1..=150).map(result).collect()).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let fifth = node.search("q=a&page=5").await;
    assert_eq!(urls(&fifth), numbered(81..=100));
    assert_eq!((fifth.page, fifth.has_next), (Some(5), false));
    let fourth = node.search("q=a&page=4").await;
    assert!(fourth.has_next);
}

#[tokio::test]
async fn a_later_page_without_a_held_ranking_or_past_its_time_searches_anew() {
    let index = IndexStub::start((1..=100).map(result).collect()).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url)]).await;
    let searches = || index.searches.load(Ordering::SeqCst);
    // No first page held: the second searches and keeps its ranking for the third.
    assert_eq!(urls(&node.search("q=a&page=2").await), numbered(21..=40));
    assert_eq!(urls(&node.search("q=a&page=3").await), numbered(41..=60));
    assert_eq!(searches(), 1);
    // The first page always searches anew.
    node.search("q=a").await;
    assert_eq!(searches(), 2);
    // Other switches, another user's choice or another page size are another search.
    node.search("q=a&page=2&local_only=on").await;
    node.search("q=a&page=2&limit=10").await;
    assert_eq!(searches(), 4);
    // Past its time the ranking is merged again.
    node.engine.pages.lock().unwrap().age(pages::TTL);
    assert_eq!(urls(&node.search("q=a&page=4").await), numbered(61..=80));
    assert_eq!(searches(), 5);
    node.engine.pages.lock().unwrap().age(pages::TTL);
    node.engine.pages.lock().unwrap().drop_expired();
    assert_eq!(node.engine.pages.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn peers_are_asked_once_and_a_held_page_shows_tags_made_since() {
    let host = FiltersStub::start().await;
    host.publish("useful", common::Tier::Label, 1, &[]);
    let peer_index = IndexStub::start((101..=130).map(result).collect()).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let index = IndexStub::start((1..=30).map(result).collect()).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_PEERS", &peer.entry("high", true)),
        ("MYRIAD_SUBSCRIPTIONS", &host.entry("useful", "label")),
    ])
    .await;
    node.poll().await;
    let first = node.search("q=a").await;
    assert_eq!(first.results.len(), 20);
    assert_eq!(peer_index.searches.load(Ordering::SeqCst), 1);
    // A page further down, tagged after the merge.
    let second = node.search("q=a&page=2").await;
    let tagged = second.results[0].url.clone();
    let tag = serde_json::json!({
        "url": tagged, "filter": "useful", "action": "belongs", "visitor": "visitor-aaaaaaaaaaaa",
    });
    assert_eq!(node.post("/tags", tag).await.status(), 200);
    let again = node.search("q=a&page=2").await;
    assert_eq!(again.results[0].url, tagged);
    assert_eq!(again.results[0].labels, ["useful"]);
    assert_eq!(urls(&again), urls(&second), "the same ranking");
    assert_eq!(again.peers, first.peers, "the first page's peer reports");
    assert_eq!(index.searches.load(Ordering::SeqCst), 1);
    assert_eq!(peer_index.searches.load(Ordering::SeqCst), 1, "asked once");
    // Sixty merged results: three pages, the third full, the fourth empty.
    assert_eq!(node.search("q=a&page=3").await.results.len(), 20);
    assert!(node.search("q=a&page=4").await.results.is_empty());
}
