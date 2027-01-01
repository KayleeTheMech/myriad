use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{Router, body::Bytes, response::IntoResponse, routing::post};
use ed25519_dalek::SigningKey;
use tokio::net::TcpListener;

use common::test_support::until as wait_for;
use common::{
    FederationAnswer, FederationRequest, FederationResult, FilterId, FiltersReport, FiltersSummary,
    NodeInfo, PeerOutcome, PeerState, SearchFilters, SearchResult, SkipReason, SkippedFilter,
    Stamp, Tier, Trust, VerifyOutcome, cut, signing,
};

use super::fan_out::{
    Answer, FIRST_BACKOFF, Hit, MAX_ANSWER_BYTES, MAX_CACHE_ENTRIES, MAX_TITLE_CHARS,
    MAX_URL_BYTES, RATE_LIMIT_PAUSE, checked_hits, store_in_cache,
};
use super::peer_state::is_suspended;
use super::*;
use crate::federation::MAX_RESULTS;
use crate::keys;
use crate::testutil::*;

fn outcomes(response: &common::SearchResponse) -> Vec<PeerOutcome> {
    response.peers.iter().map(|peer| peer.outcome).collect()
}

fn urls(response: &common::SearchResponse) -> Vec<&str> {
    response.results.iter().map(|r| r.url.as_str()).collect()
}

fn weight(node: &Node, peer: usize) -> f64 {
    node.engine.runtime.lock().unwrap()[peer].weight
}

fn fails(node: &Node, peer: usize) -> u32 {
    node.engine.runtime.lock().unwrap()[peer].fails_in_row
}

fn saved(dir: &Path) -> BTreeMap<String, SavedPeer> {
    load_saved(&dir.join("peers.json")).unwrap()
}

/// Accepts connections, counts them and closes them unanswered.
async fn counting_listener() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    (url, count)
}

#[derive(Clone, Copy)]
enum Rogue {
    /// Answers correctly but ignores `to`, as nodes from before D0070 do.
    IgnoresTo,
    ChangedBody,
    Unsigned,
    OtherNonce,
    /// Validly signed, but larger than `MAX_ANSWER_BYTES`.
    Oversize,
}

/// A peer that answers with one page but breaks the protocol as `mode` says.
async fn rogue_peer(mode: Rogue, key: SigningKey) -> String {
    let handler = move |body: Bytes| async move {
        let request: FederationRequest = serde_json::from_slice(&body).unwrap();
        let answer = |url: &str| FederationAnswer {
            nonce: match mode {
                Rogue::OtherNonce => signing::nonce(),
                _ => request.nonce.clone(),
            },
            results: vec![FederationResult {
                title: "rogue".into(),
                url: url.into(),
                snippet: match mode {
                    Rogue::Oversize => "x".repeat(MAX_ANSWER_BYTES),
                    _ => "rogue".into(),
                },
                rank: 1,
            }],
            or_fallback: false,
            filters: None,
        };
        let signed = serde_json::to_vec(&answer("http://rogue.test/1")).unwrap();
        let headers = keys::sign(&key, &signed);
        let body = match mode {
            Rogue::ChangedBody => serde_json::to_vec(&answer("http://rogue.test/2")).unwrap(),
            _ => signed,
        };
        match mode {
            Rogue::Unsigned => ([(signing::PROTOCOL_HEADER, "1")], body).into_response(),
            _ => (headers, body).into_response(),
        }
    };
    serve(Router::new().route("/federation/search", post(handler))).await
}

fn rogue_entry(url: &str, key: &SigningKey) -> String {
    format!("{url} high {}", signing::encode_key(&key.verifying_key()))
}

#[tokio::test]
async fn a_peers_redirect_is_not_followed() {
    let (target, connections) = counting_listener().await;
    let redirecting = serve(Router::new().route(
        "/federation/search",
        post(move || async move {
            (
                axum::http::StatusCode::TEMPORARY_REDIRECT,
                [(
                    axum::http::header::LOCATION,
                    format!("{target}/search?q=chosen"),
                )],
            )
        }),
    ))
    .await;
    let local = IndexStub::start(vec![page("a.test", 1)]).await;
    let peers = rogue_entry(&redirecting, &random_key());
    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;

    let response = node.search("q=x").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Error]);
    assert_eq!(urls(&response), ["http://a.test/1"]);
    assert_eq!(connections.load(Ordering::SeqCst), 0);
    assert_eq!(local.searches.load(Ordering::SeqCst), 1);
}

fn hit(result: SearchResult, rank: u32) -> Hit {
    Hit {
        id: common::canonical_page_id(&result.url).unwrap(),
        rank,
        result,
    }
}

fn answer(peer: usize, hits: Vec<Hit>) -> Answer {
    Answer {
        peer,
        hits,
        or_fallback: false,
        fresh: false,
    }
}

/// An engine whose peer 0 is high trust and peer 1 low trust; neither is ever asked.
async fn merging_node(vars: &[(&str, &str)]) -> Node {
    let peers = format!(
        "http://127.0.0.1:1 high {},http://127.0.0.1:2 low",
        signing::encode_key(&random_key().verifying_key())
    );
    let mut vars = vars.to_vec();
    // Match classes are on by default; these tests check the fusion order unless they ask.
    if !vars.iter().any(|(name, _)| *name == "MYRIAD_MATCH_CLASSES") {
        vars.push(("MYRIAD_MATCH_CLASSES", "false"));
    }
    vars.push(("MYRIAD_PEERS", &peers));
    vars.push(("MYRIAD_INDEX_URL", "http://127.0.0.1:1"));
    Node::start(&vars).await
}

fn scored(merged: &[(f64, SearchResult)]) -> Vec<(&str, f64, &str)> {
    merged
        .iter()
        .map(|(score, r)| (r.url.as_str(), *score, r.title.as_str()))
        .collect()
}

#[tokio::test]
async fn variants_of_a_page_by_trailing_slash_or_locale_are_one_result() {
    let at = |url: &str| SearchResult {
        url: url.into(),
        ..page("a.test", 1)
    };
    let local = vec![
        at("http://a.test/about?set-locale=de_DE"),
        at("http://a.test/about"),
        at("http://a.test/about/?set-locale=en_US"),
        at("http://a.test/about?page=2&set-locale=en_US"),
    ];
    let answers = [answer(0, vec![hit(at("http://a.test/about/"), 1)])];
    let node = merging_node(&[]).await;
    let (merged, _) = merge(
        &node.engine,
        "about",
        local,
        &answers,
        SHOWN_RESULTS,
        0,
        None,
        vec![],
    );
    let urls: Vec<&str> = merged.iter().map(|(_, r)| r.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "http://a.test/about?set-locale=de_DE",
            "http://a.test/about?page=2&set-locale=en_US"
        ]
    );
}

#[tokio::test]
async fn a_blocked_variant_of_a_page_is_the_one_shown() {
    let at = |url: &str, blocked: bool| SearchResult {
        url: url.into(),
        blocked,
        ..page("a.test", 1)
    };
    let local = vec![
        at("http://a.test/about", false),
        at("http://a.test/about/", true),
    ];
    let node = merging_node(&[]).await;
    let (merged, _) = merge(
        &node.engine,
        "about",
        local,
        &[],
        SHOWN_RESULTS,
        0,
        None,
        vec![],
    );
    assert_eq!(merged.len(), 1);
    assert_eq!(merged[0].1.url, "http://a.test/about/");
    assert!(merged[0].1.blocked);
}

#[test]
fn match_class_is_exact_title_then_all_words_then_the_rest() {
    use super::merge::match_class;
    assert_eq!(match_class("water", "Water"), 0);
    assert_eq!(match_class("  WATER! ", "water"), 0);
    assert_eq!(match_class("water", "Water - Wikipedia"), 0);
    assert_eq!(match_class("water", "Water | Encyclopedia"), 0);
    assert_eq!(match_class("water", "Water pollution"), 1);
    assert_eq!(match_class("pollution water", "Water pollution"), 1);
    assert_eq!(match_class("water", "Fire - Water"), 1);
    assert_eq!(match_class("water", "Fire"), 2);
    assert_eq!(match_class("water fire", "Water"), 2);
    assert_eq!(match_class("", "Water"), 2);
    // Whole words, not substrings.
    assert_eq!(match_class("water", "Waterfall"), 2);
}

#[test]
fn match_class_lowercases_and_splits_non_ascii_titles() {
    use super::merge::match_class;
    assert_eq!(match_class("straße", "Straße"), 0);
    assert_eq!(match_class("über uns", "Über Uns - Beispiel GmbH"), 0);
    assert_eq!(match_class("ÜBER", "über uns"), 1);
    assert_eq!(match_class("fête", "La Fête de la musique"), 1);
    assert_eq!(match_class("été", "Été – Wikipédia"), 0);
    assert_eq!(match_class("ete", "Été"), 2);
}

#[tokio::test]
async fn merge_ranks_a_peers_exact_title_first_only_with_match_classes_on() {
    let titled = |host: &str, n: u32, title: &str| SearchResult {
        title: title.into(),
        ..page(host, n)
    };
    let local = || {
        (1..=3)
            .map(|n| titled("a.test", n, &format!("Water {n} pollution")))
            .collect::<Vec<_>>()
    };
    let answers = || {
        [answer(
            0,
            vec![hit(titled("c.test", 1, "Water - Wikipedia"), 10)],
        )]
    };
    let urls = |merged: &[(f64, SearchResult)]| -> Vec<String> {
        merged.iter().map(|(_, r)| r.url.clone()).collect()
    };

    let off = merging_node(&[]).await;
    let (merged, _) = merge(
        &off.engine,
        "water",
        local(),
        &answers(),
        SHOWN_RESULTS,
        0,
        None,
        vec![],
    );
    assert_eq!(
        urls(&merged),
        [
            "http://a.test/1",
            "http://a.test/2",
            "http://a.test/3",
            "http://c.test/1"
        ]
    );

    let on = merging_node(&[("MYRIAD_MATCH_CLASSES", "true")]).await;
    let (merged, _) = merge(
        &on.engine,
        "water",
        local(),
        &answers(),
        SHOWN_RESULTS,
        0,
        None,
        vec![],
    );
    assert_eq!(
        urls(&merged),
        [
            "http://c.test/1",
            "http://a.test/1",
            "http://a.test/2",
            "http://a.test/3"
        ]
    );
}

#[tokio::test]
async fn a_favored_result_comes_before_an_exact_title_that_is_not() {
    let host = FiltersStub::start().await;
    host.publish("useful", common::Tier::Label, 1, &["page:a.test/3"]);
    let subscriptions = host.entry("useful", "favor");
    let on = merging_node(&[
        ("MYRIAD_MATCH_CLASSES", "true"),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
    ])
    .await;
    on.poll().await;
    let titled = |host: &str, n: u32, title: &str| SearchResult {
        title: title.into(),
        ..page(host, n)
    };
    let local = (1..=3)
        .map(|n| titled("a.test", n, &format!("Water {n} pollution")))
        .collect();
    let answers = [answer(
        0,
        vec![hit(titled("c.test", 1, "Water - Wikipedia"), 1)],
    )];
    let (merged, _) = merge(
        &on.engine,
        "water",
        local,
        &answers,
        SHOWN_RESULTS,
        0,
        None,
        vec![],
    );
    let urls: Vec<&str> = merged.iter().map(|(_, r)| r.url.as_str()).collect();
    // Favored first, then the title match class, then the score.
    assert_eq!(
        urls,
        [
            "http://a.test/3",
            "http://c.test/1",
            "http://a.test/1",
            "http://a.test/2"
        ]
    );
}

/// Favored and slop (a), favored only (b), slop only (c), disfavored and slop (d). A peer also
/// returns a and a page of its own that the favoring filter holds (e).
#[tokio::test]
async fn a_favor_and_a_slop_penalty_cancel_and_the_result_says_so() {
    let host = FiltersStub::start().await;
    host.publish(
        "useful",
        common::Tier::Label,
        1,
        &["page:a.test/1", "page:b.test/1", "page:e.test/1"],
    );
    host.publish("stance", common::Tier::Label, 1, &["page:d.test/1"]);
    let subscriptions = [
        host.entry("useful", "favor"),
        host.entry("stance", "disfavor"),
    ]
    .join(",");
    let node = merging_node(&[("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    node.poll().await;
    let slop = |host: &str| SearchResult {
        slop_host: true,
        ..page(host, 1)
    };
    let local = vec![
        slop("a.test"),
        page("b.test", 1),
        slop("c.test"),
        slop("d.test"),
    ];
    let answers = [answer(
        0,
        vec![hit(page("a.test", 1), 1), hit(page("e.test", 1), 2)],
    )];
    let (merged, _) = merge(
        &node.engine,
        "q",
        local,
        &answers,
        SHOWN_RESULTS,
        0,
        None,
        vec![],
    );
    let seen: Vec<(&str, bool)> = merged
        .iter()
        .map(|(_, r)| (r.url.as_str(), r.slop_host))
        .collect();
    // Favored first: b, and the peer's own e, which the local node cannot know the slop share
    // of. a ranks as if neither applied, c as it is, d keeps its disfavor.
    assert_eq!(
        seen,
        [
            ("http://b.test/1", false),
            ("http://e.test/1", false),
            ("http://a.test/1", true),
            ("http://c.test/1", false),
            ("http://d.test/1", false),
        ]
    );
    let score = |url: &str| merged.iter().find(|(_, r)| r.url == url).unwrap().0;
    assert!(score("http://d.test/1") < score("http://c.test/1"));
    assert_eq!(
        merged[2].1.labels,
        ["useful"],
        "the favoring filter's badge stays beside the note"
    );
}

#[tokio::test]
async fn merge_classes_keep_score_order_within_a_class() {
    let on = merging_node(&[("MYRIAD_MATCH_CLASSES", "true")]).await;
    // No title matches: one class, so the order is the fusion order.
    let local = vec![page("a.test", 1), page("a.test", 2)];
    let answers = [answer(0, vec![hit(page("c.test", 1), 1)])];
    let (merged, _) = merge(
        &on.engine,
        "water",
        local,
        &answers,
        SHOWN_RESULTS,
        0,
        None,
        vec![],
    );
    let urls: Vec<&str> = merged.iter().map(|(_, r)| r.url.as_str()).collect();
    assert_eq!(
        urls,
        ["http://a.test/1", "http://c.test/1", "http://a.test/2"]
    );
}

#[tokio::test]
async fn merge_scores_follow_the_formula_with_configured_weights_and_bonus() {
    let node = merging_node(&[
        ("MYRIAD_RRF_WEIGHT_LOCAL", "1.5"),
        ("MYRIAD_RRF_WEIGHT_HIGH", "2"),
        ("MYRIAD_RRF_WEIGHT_LOW", "0.5"),
        ("MYRIAD_MERGE_SOURCE_BONUS", "0.2"),
    ])
    .await;
    let titled = |host: &str, title: &str| SearchResult {
        title: title.into(),
        ..page(host, 1)
    };
    let local = vec![page("a.test", 1), page("b.test", 1)];
    let high = answer(0, vec![hit(titled("c.test", "from high"), 1)]);
    let low = answer(
        1,
        vec![
            hit(titled("b.test", "from low"), 1),
            hit(titled("c.test", "from low"), 2),
        ],
    );
    let answers = [high, low];
    let (merged, low_trust) = merge(
        &node.engine,
        "q",
        local,
        &answers,
        SHOWN_RESULTS,
        5,
        None,
        vec![],
    );

    // Best weighted score, plus 0.2 of it per extra source. Without the bonus a.test/1 would
    // rank above b.test/1; with the old sum, c.test/1 would score 2/61 + 0.5/62.
    let expected = [
        ("http://c.test/1", 2.0 / 61.0 * 1.2, "from high"),
        ("http://b.test/1", 1.5 / 62.0 * 1.2, "b.test page 1"),
        ("http://a.test/1", 1.5 / 61.0, "a.test page 1"),
    ];
    let scores = scored(&merged);
    assert_eq!(scores.len(), expected.len(), "{scores:?}");
    for ((url, score, title), (e_url, e_score, e_title)) in scores.iter().zip(expected) {
        assert_eq!((*url, *title), (e_url, e_title));
        assert!(
            (score - e_score).abs() < 1e-12,
            "{url}: {score} vs {e_score}"
        );
    }
    assert!(low_trust.is_empty());
}

#[tokio::test]
async fn merge_cuts_to_shown_and_lists_low_trust_only_pages_beyond_it() {
    let node = merging_node(&[]).await;
    let local: Vec<SearchResult> = (1..=100).map(|n| page("a.test", n)).collect();
    let high = answer(0, vec![hit(page("c.test", 1), 90)]);
    let mut low_hits = vec![
        hit(page("b.test", 1), 1),
        hit(page("a.test", 90), 2),
        hit(page("c.test", 1), 3),
    ];
    low_hits.extend((2..=8).map(|n| hit(page("b.test", n), n + 2)));
    let answers = [high, answer(1, low_hits)];

    let (merged, low_trust) = merge(
        &node.engine,
        "q",
        local.clone(),
        &answers,
        SHOWN_RESULTS,
        5,
        None,
        vec![],
    );
    let urls = |list: &[(f64, SearchResult)]| -> Vec<String> {
        list.iter().map(|(_, r)| r.url.clone()).collect()
    };
    let expected: Vec<String> = (1..=20).map(|n| format!("http://a.test/{n}")).collect();
    assert_eq!(urls(&merged), expected);
    // Pages a local or high-trust source also returned are not low-trust only.
    let expected: Vec<String> = (1..=5).map(|n| format!("http://b.test/{n}")).collect();
    assert_eq!(urls(&low_trust), expected);

    // A low-trust rank 1 scores 0.5/61 = 1/122: below local ranks 1 to 61, tied with rank
    // 62, which stays ahead as local. So it is 63rd, outside 20 and inside 100.
    let only_b = answer(1, (1..=100).map(|n| hit(page("b.test", n), n)).collect());
    let (all, low_trust) = merge(
        &node.engine,
        "q",
        local,
        &[only_b],
        MAX_RESULTS,
        0,
        None,
        vec![],
    );
    assert_eq!(all.len(), MAX_RESULTS);
    let low = all.iter().position(|(_, r)| r.url == "http://b.test/1");
    assert_eq!(low, Some(62));
    assert!(low_trust.is_empty());
}

#[test]
fn peer_results_are_checked() {
    let long = "word ".repeat(50);
    let results = vec![
        FederationResult {
            title: "t".into(),
            url: "https://b.test/1?utm_source=x".into(),
            snippet: long.clone(),
            rank: 1,
        },
        FederationResult {
            title: "t".into(),
            url: "mailto:someone@b.test".into(),
            snippet: String::new(),
            rank: 2,
        },
        FederationResult {
            title: "again".into(),
            url: "http://b.test/1".into(),
            snippet: String::new(),
            rank: 3,
        },
        FederationResult {
            title: "t".into(),
            url: "http://b.test/2".into(),
            snippet: "short".into(),
            rank: 1,
        },
    ];
    let hits = checked_hits(results, 12);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].id, "b.test/1");
    assert_eq!(hits[0].result.snippet, "word word");
    assert_eq!(hits[0].rank, 1);
    // Two results claimed rank 1; the second counts as rank 2.
    assert_eq!((hits[1].id.as_str(), hits[1].rank), ("b.test/2", 2));
    assert_eq!(cut("abcdefghij", 4), "abcd");
    assert_eq!(cut("ab cd", 10), "ab cd");
}

#[tokio::test]
async fn bad_answers_are_dropped_and_the_others_merged() {
    let honest_index = IndexStub::start(vec![page("b.test", 1)]).await;
    let honest = Node::start(&[("MYRIAD_INDEX_URL", &honest_index.url)]).await;
    let mispinned_index = IndexStub::start(vec![page("m.test", 1)]).await;
    let mispinned = Node::start(&[("MYRIAD_INDEX_URL", &mispinned_index.url)]).await;
    let key = random_key();
    let changed = rogue_peer(Rogue::ChangedBody, key.clone()).await;
    let unsigned = rogue_peer(Rogue::Unsigned, key.clone()).await;
    let other_nonce = rogue_peer(Rogue::OtherNonce, key.clone()).await;
    let oversize = rogue_peer(Rogue::Oversize, key.clone()).await;
    let old_mispinned = rogue_peer(Rogue::IgnoresTo, random_key()).await;
    let local = IndexStub::start(vec![page("a.test", 1)]).await;
    let peers = [
        honest.entry("high", true),
        rogue_entry(&changed, &key),
        rogue_entry(&unsigned, &key),
        rogue_entry(&other_nonce, &key),
        // An honest peer under another key than the pinned one: it refuses with 421.
        rogue_entry(&mispinned.federation, &random_key()),
        rogue_entry(&oversize, &key),
        // The same with a peer that ignores `to`: its answer fails the key check.
        rogue_entry(&old_mispinned, &key),
    ]
    .join(",");
    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;

    let response = node.search("q=x").await;
    assert_eq!(
        outcomes(&response),
        [
            PeerOutcome::Answered,
            PeerOutcome::BadSignature,
            PeerOutcome::BadSignature,
            PeerOutcome::Error,
            PeerOutcome::KeyMismatch,
            PeerOutcome::Error,
            PeerOutcome::KeyMismatch,
        ]
    );
    assert_eq!(mispinned_index.searches.load(Ordering::SeqCst), 0);
    assert_eq!(urls(&response), ["http://a.test/1", "http://b.test/1"]);
    assert_eq!(response.peers[0].trust, Trust::High);
    // Every peer gave an HTTP response, so none backs off.
    let runtime = node.engine.runtime.lock().unwrap();
    assert!(runtime.iter().all(|peer| peer.retry_at.is_none()));
}

/// A signed request as a relay saw it: body and signature headers.
type Seen = Arc<std::sync::Mutex<Vec<(Vec<u8>, Vec<(&'static str, String)>)>>>;

/// Passes federation requests on to `target` unchanged and keeps a copy of each, as a peer
/// forwarding requests could.
async fn relay(target: &str) -> (String, Seen) {
    let seen = Seen::default();
    let kept = seen.clone();
    let target = format!("{target}/federation/search");
    let handler = move |headers: axum::http::HeaderMap, body: Bytes| async move {
        let names = [
            keys::KEY_HEADER,
            keys::SIGNATURE_HEADER,
            signing::PROTOCOL_HEADER,
        ];
        let signature: Vec<(&'static str, String)> = names
            .into_iter()
            .filter_map(|name| Some((name, headers.get(name)?.to_str().ok()?.to_owned())))
            .collect();
        kept.lock()
            .unwrap()
            .push((body.to_vec(), signature.clone()));
        let (status, headers, body) = pass_on(&target, &body, &signature).await;
        (status, headers, body).into_response()
    };
    let url = serve(Router::new().route("/federation/search", post(handler))).await;
    (url, seen)
}

async fn pass_on(
    url: &str,
    body: &[u8],
    signature: &[(&'static str, String)],
) -> (reqwest::StatusCode, axum::http::HeaderMap, Bytes) {
    let mut request = reqwest::Client::new()
        .post(url)
        .header("content-type", "application/json")
        .body(body.to_vec());
    for (name, value) in signature {
        request = request.header(*name, value);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let mut headers = axum::http::HeaderMap::new();
    for name in [
        keys::KEY_HEADER,
        keys::SIGNATURE_HEADER,
        signing::PROTOCOL_HEADER,
    ] {
        if let Some(value) = response.headers().get(name) {
            headers.insert(name, value.clone());
        }
    }
    (status, headers, response.bytes().await.unwrap())
}

fn to_of(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<FederationRequest>(body)
        .unwrap()
        .to
}

#[tokio::test]
async fn a_request_bound_to_its_recipient_is_refused_by_any_node_it_is_passed_on_to() {
    let b_index = IndexStub::start(vec![page("b.test", 1)]).await;
    let b = Node::start(&[("MYRIAD_INDEX_URL", &b_index.url)]).await;
    let c_index = IndexStub::start(vec![page("c.test", 1)]).await;
    let c = Node::start(&[("MYRIAD_INDEX_URL", &c_index.url)]).await;
    let (relay_url, seen) = relay(&b.federation).await;
    let a_index = IndexStub::start(vec![]).await;
    let a = Node::start(&[
        ("MYRIAD_INDEX_URL", &a_index.url),
        (
            "MYRIAD_PEERS",
            &format!("{relay_url} high {}", b.engine.public_key),
        ),
    ])
    .await;

    let response = a.search("q=x").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Answered]);
    let (body, signature) = seen.lock().unwrap()[0].clone();
    assert_eq!(to_of(&body), Some(b.engine.public_key.clone()));
    // B passes A's request on to C within its validity window.
    let url = format!("{}/federation/search", c.federation);
    let (status, _, _) = pass_on(&url, &body, &signature).await;
    assert_eq!(status, 421);
    assert_eq!(c_index.searches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn only_the_first_request_to_a_peer_without_a_known_key_is_unbound() {
    let b_index = IndexStub::start(vec![page("b.test", 1)]).await;
    let b = Node::start(&[("MYRIAD_INDEX_URL", &b_index.url)]).await;
    let (relay_url, seen) = relay(&b.federation).await;
    let a_index = IndexStub::start(vec![]).await;
    let a = Node::start(&[
        ("MYRIAD_INDEX_URL", &a_index.url),
        ("MYRIAD_PEERS", &format!("{relay_url} low")),
    ])
    .await;

    for query in ["q=x&low_trust=on", "q=y&low_trust=on"] {
        let response = a.search(query).await;
        assert_eq!(outcomes(&response), [PeerOutcome::Answered], "{query}");
    }
    let seen = seen.lock().unwrap();
    assert_eq!(to_of(&seen[0].0), None, "first request, key unknown");
    assert_eq!(to_of(&seen[1].0), Some(b.engine.public_key.clone()));
}

#[tokio::test]
async fn the_answer_cache_drops_its_oldest_entry_when_full() {
    let node = merging_node(&[]).await;
    let start = Instant::now();
    {
        let mut cache = node.engine.cache.lock().unwrap();
        for i in 0..MAX_CACHE_ENTRIES {
            // Oldest first, all within the lifetime.
            let at = start - Duration::from_millis((MAX_CACHE_ENTRIES - i) as u64);
            cache.insert((format!("q{i}"), 0, None), (at, Vec::new(), false, None));
        }
    }
    let key = |query: &str, peer| (query.to_owned(), peer, None);
    // Replacing a held answer drops nothing.
    store_in_cache(&node.engine, key("q5", 0), &[], false, None);
    assert_eq!(node.engine.cache.lock().unwrap().len(), MAX_CACHE_ENTRIES);
    store_in_cache(&node.engine, key("new", 0), &[], false, None);
    store_in_cache(&node.engine, key("newer", 1), &[], false, None);
    let cache = node.engine.cache.lock().unwrap();
    assert_eq!(cache.len(), MAX_CACHE_ENTRIES);
    for gone in ["q0", "q1"] {
        assert!(!cache.contains_key(&key(gone, 0)), "{gone}");
    }
    for kept in ["q2", "q5", "new"] {
        assert!(cache.contains_key(&key(kept, 0)), "{kept}");
    }
    assert!(cache.contains_key(&key("newer", 1)));
}

#[tokio::test]
async fn a_peer_that_accepts_and_drops_the_connection_backs_off() {
    let (dropping, connections) = counting_listener().await;
    let peers = rogue_entry(&dropping, &random_key());
    let local = IndexStub::start(vec![page("a.test", 1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;

    assert_eq!(outcomes(&node.search("q=x").await), [PeerOutcome::Error]);
    assert!(connections.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        node.engine.runtime.lock().unwrap()[0].backoff,
        FIRST_BACKOFF
    );
    assert_eq!(
        outcomes(&node.search("q=y").await),
        [PeerOutcome::BackingOff]
    );
}

#[tokio::test]
async fn a_429_does_not_shorten_a_longer_backoff() {
    let local = IndexStub::start(vec![page("a.test", 1)]).await;
    let peers = rogue_entry("http://127.0.0.1:1", &random_key());
    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;
    let long = Instant::now() + Duration::from_secs(1800);
    node.engine.runtime.lock().unwrap()[0].retry_at = Some(long);
    super::fan_out::rate_limited(&node.engine, 0);
    assert_eq!(node.engine.runtime.lock().unwrap()[0].retry_at, Some(long));
}

#[tokio::test]
async fn a_peer_answering_429_backs_off_and_is_not_asked_by_the_next_search() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let limiting = serve(Router::new().route(
        "/federation/search",
        post(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            async { axum::http::StatusCode::TOO_MANY_REQUESTS }
        }),
    ))
    .await;
    let peers = rogue_entry(&limiting, &random_key());
    let local = IndexStub::start(vec![page("a.test", 1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;

    assert_eq!(outcomes(&node.search("q=x").await), [PeerOutcome::Error]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    {
        let runtime = node.engine.runtime.lock().unwrap();
        assert!(
            runtime[0].backoff.is_zero(),
            "a 429 does not start doubling"
        );
        let pause = runtime[0].retry_at.unwrap() - Instant::now();
        assert!(pause <= RATE_LIMIT_PAUSE, "{pause:?}");
    }
    assert_eq!(
        outcomes(&node.search("q=y").await),
        [PeerOutcome::BackingOff]
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1, "not asked again");

    // Every further 429 pauses the same short time; the peer is asked again once it is over.
    for round in 2..=4 {
        node.engine.runtime.lock().unwrap()[0].retry_at = Some(Instant::now());
        assert_eq!(outcomes(&node.search("q=x").await), [PeerOutcome::Error]);
        assert_eq!(calls.load(Ordering::SeqCst), round);
        let runtime = node.engine.runtime.lock().unwrap();
        assert!(runtime[0].backoff.is_zero());
        assert!(runtime[0].retry_at.unwrap() - Instant::now() <= RATE_LIMIT_PAUSE);
    }
}

#[tokio::test]
async fn a_burst_of_searches_sends_at_most_the_bucket_and_earns_no_429() {
    let started = Instant::now();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let refused = Arc::new(AtomicUsize::new(0));
    let limited = refused.clone();
    let peer = serve(Router::new().route(
        "/federation/search",
        post(move || {
            // A peer whose own budget is 5 requests plus 1 per second.
            let allowed = 5 + started.elapsed().as_secs() as usize;
            let status = if counted.fetch_add(1, Ordering::SeqCst) >= allowed {
                limited.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::TOO_MANY_REQUESTS
            } else {
                axum::http::StatusCode::INTERNAL_SERVER_ERROR
            };
            async move { status }
        }),
    ))
    .await;
    let peers = rogue_entry(&peer, &random_key());
    let local = IndexStub::start(vec![page("a.test", 1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_PEER_SEARCH_RATE", "1,5"),
    ])
    .await;

    let mut skipped = 0;
    for n in 0..50 {
        // A 500 answer is no transport failure, so only the bucket keeps the peer out.
        let reports = outcomes(&node.search(&format!("q=w{n}")).await);
        if reports == [PeerOutcome::BackingOff] {
            skipped += 1;
        }
    }
    // The burst, plus one token for each second the loop took.
    let allowed = 5 + started.elapsed().as_secs() as usize;
    let sent = calls.load(Ordering::SeqCst);
    assert!(
        (5..=allowed).contains(&sent),
        "{sent} sent, {allowed} allowed"
    );
    assert_eq!(skipped, 50 - sent);
    assert_eq!(refused.load(Ordering::SeqCst), 0, "no 429 was earned");
}

#[test]
fn long_peer_titles_are_cut_and_long_urls_dropped() {
    let long_path = "a".repeat(MAX_URL_BYTES);
    let result = |url: String, rank| FederationResult {
        title: "word ".repeat(100),
        url,
        snippet: String::new(),
        rank,
    };
    let hits = checked_hits(
        vec![
            result(format!("http://b.test/{long_path}"), 1),
            result("http://b.test/1".into(), 2),
        ],
        160,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "b.test/1");
    assert!(hits[0].result.title.chars().count() <= MAX_TITLE_CHARS);
    assert!(hits[0].result.title.starts_with("word word"));
}

#[tokio::test]
async fn low_peer_key_is_saved_on_first_answer_and_survives_restart() {
    let dir = tempfile::tempdir().unwrap();
    let peer_dir = tempfile::tempdir().unwrap();
    let peer_index = IndexStub::start(vec![page("b.test", 1)]).await;
    let peer = Node::start_in(peer_dir.path(), &[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let local = IndexStub::start(vec![]).await;
    let peers = peer.entry("low", false);
    let vars = [
        ("MYRIAD_INDEX_URL", local.url.as_str()),
        ("MYRIAD_PEERS", &peers),
    ];

    let node = Node::start_in(dir.path(), &vars).await;
    assert_eq!(outcomes(&node.search("q=x").await), [PeerOutcome::NotAsked]);
    assert!(saved(dir.path()).is_empty(), "not asked, nothing saved");
    let response = node.search("q=x&low_trust=on").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Answered]);
    assert_eq!(urls(&response), ["http://b.test/1"]);
    assert_eq!(
        saved(dir.path())[&peer.federation].key.as_deref(),
        Some(peer.engine.public_key.as_str())
    );
    node.stop().await;

    let restarted = Node::start_in(dir.path(), &vars).await;
    let response = restarted.search("q=y&low_trust=on").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Answered]);
    restarted.stop().await;

    // Another key at the same address.
    let address = peer.federation.trim_start_matches("http://").to_owned();
    peer.stop().await;
    let impostor_dir = tempfile::tempdir().unwrap();
    let impostor = Node::start_on(
        &address,
        impostor_dir.path(),
        &[("MYRIAD_INDEX_URL", &peer_index.url)],
    )
    .await;
    let again = Node::start_in(dir.path(), &vars).await;
    let response = again.search("q=z&low_trust=on").await;
    assert_eq!(outcomes(&response), [PeerOutcome::KeyMismatch]);
    assert!(response.results.is_empty());
    assert_ne!(
        saved(dir.path())[&impostor.federation].key.as_deref(),
        Some(impostor.engine.public_key.as_str())
    );
}

#[tokio::test]
async fn slow_peer_is_dropped_and_the_others_arrive_within_the_overall_timeout() {
    let fast_index = IndexStub::start(vec![page("b.test", 1)]).await;
    let fast = Node::start(&[("MYRIAD_INDEX_URL", &fast_index.url)]).await;
    let slow_index = IndexStub::slow(vec![page("c.test", 1)], Duration::from_secs(3)).await;
    let slow = Node::start(&[("MYRIAD_INDEX_URL", &slow_index.url)]).await;
    let local = IndexStub::start(vec![page("a.test", 1)]).await;
    let peers = [fast.entry("high", true), slow.entry("high", true)].join(",");
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_PEER_TIMEOUT_MS", "300"),
        ("MYRIAD_FEDERATION_TIMEOUT_MS", "1500"),
    ])
    .await;

    let started = Instant::now();
    let response = node.search("q=x").await;
    let elapsed = started.elapsed();
    assert_eq!(
        outcomes(&response),
        [PeerOutcome::Answered, PeerOutcome::Timeout]
    );
    assert_eq!(urls(&response), ["http://a.test/1", "http://b.test/1"]);
    assert!(elapsed < Duration::from_millis(1500), "{elapsed:?}");
}

#[tokio::test]
async fn overall_timeout_bounds_peers_but_never_local_results() {
    let slow_index = IndexStub::slow(vec![page("c.test", 1)], Duration::from_secs(3)).await;
    let slow = Node::start(&[("MYRIAD_INDEX_URL", &slow_index.url)]).await;
    let local = IndexStub::slow(vec![page("a.test", 1)], Duration::from_millis(500)).await;
    let peers = slow.entry("high", true);
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_PEER_TIMEOUT_MS", "5000"),
        ("MYRIAD_FEDERATION_TIMEOUT_MS", "200"),
    ])
    .await;
    let started = Instant::now();
    let response = node.search("q=x").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Timeout]);
    assert_eq!(urls(&response), ["http://a.test/1"]);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn dead_peer_backs_off_doubling_up_to_an_hour_and_is_asked_after_it_answers() {
    let peer_dir = tempfile::tempdir().unwrap();
    let peer_index = IndexStub::start(vec![page("b.test", 1)]).await;
    let peer = Node::start_in(peer_dir.path(), &[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let peers = peer.entry("high", true);
    let address = peer.federation.trim_start_matches("http://").to_owned();
    peer.stop().await;

    let local = IndexStub::start(vec![]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_PEER_SEARCH_RATE", "1000,1000"),
    ])
    .await;
    let backoff = || node.engine.runtime.lock().unwrap()[0].backoff;
    let expire = || node.engine.runtime.lock().unwrap()[0].retry_at = Some(Instant::now());

    assert_eq!(outcomes(&node.search("q=x").await), [PeerOutcome::Error]);
    assert_eq!(backoff(), Duration::from_secs(30));
    assert_eq!(
        outcomes(&node.search("q=x").await),
        [PeerOutcome::BackingOff]
    );
    assert_eq!(
        backoff(),
        Duration::from_secs(30),
        "skipping does not double"
    );
    for secs in [60, 120, 240, 480, 960, 1920, 3600, 3600] {
        expire();
        assert_eq!(outcomes(&node.search("q=x").await), [PeerOutcome::Error]);
        assert_eq!(backoff(), Duration::from_secs(secs));
    }

    let _back = Node::start_on(
        &address,
        peer_dir.path(),
        &[("MYRIAD_INDEX_URL", &peer_index.url)],
    )
    .await;
    assert_eq!(
        outcomes(&node.search("q=x").await),
        [PeerOutcome::BackingOff]
    );
    expire();
    let response = node.search("q=x").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Answered]);
    assert_eq!(urls(&response), ["http://b.test/1"]);
    assert_eq!(backoff(), Duration::ZERO);
    assert!(node.engine.runtime.lock().unwrap()[0].retry_at.is_none());
}

#[tokio::test]
async fn a_page_from_two_sources_is_one_result_and_weights_order_results() {
    let mut theirs = page("blog.test", 1);
    theirs.url = "https://blog.test/1?utm_source=feed".into();
    theirs.title = "their title".into();
    let peer_index = IndexStub::start(vec![theirs, page("b.test", 1)]).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let local = IndexStub::start(vec![page("blog.test", 1), page("a.test", 2)]).await;
    let peers = peer.entry("high", true);

    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;
    let response = node.search("q=x").await;
    assert_eq!(
        urls(&response),
        ["http://blog.test/1", "http://a.test/2", "http://b.test/1"]
    );
    assert_eq!(response.results[0].title, "blog.test page 1");

    let heavy = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_RRF_WEIGHT_HIGH", "3"),
    ])
    .await;
    let response = heavy.search("q=x").await;
    assert_eq!(
        urls(&response),
        ["http://blog.test/1", "http://b.test/1", "http://a.test/2"]
    );
    assert!(!urls(&response).contains(&PRIVATE_URL));
    assert_eq!(peer_index.other.load(Ordering::SeqCst), 0);
    assert_eq!(local.other.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn low_trust_only_pages_appear_in_the_low_trust_section() {
    let local = IndexStub::start((1..=30).map(|n| page("a.test", n)).collect()).await;
    let mut theirs: Vec<SearchResult> = (1..=10).map(|n| page("b.test", n)).collect();
    // Held locally too, so not low-trust only; with its bonus it stays below the first 20.
    theirs.insert(1, page("a.test", 30));
    let low_index = IndexStub::start(theirs).await;
    let low = Node::start(&[("MYRIAD_INDEX_URL", &low_index.url)]).await;
    let peers = low.entry("low", false);
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_LOW_TRUST_SHOWN", "3"),
    ])
    .await;

    let response = node.search("q=x&low_trust=on").await;
    let expected: Vec<String> = (1..=20).map(|n| format!("http://a.test/{n}")).collect();
    assert_eq!(urls(&response), expected);
    let low_trust: Vec<&str> = response.low_trust.iter().map(|r| r.url.as_str()).collect();
    assert_eq!(
        low_trust,
        ["http://b.test/1", "http://b.test/2", "http://b.test/3"]
    );
    let response = node.search("q=x").await;
    assert!(response.low_trust.is_empty());
    assert_eq!(response.peers[0].outcome, PeerOutcome::NotAsked);
}

#[tokio::test]
async fn the_re_fetch_sample_sends_the_peer_answers_or_fallback_flag() {
    let t = Refetch::start(&[]).await;
    t.check(1, VerifyOutcome::Pass).await;
    t.peer_index.or_fallback.store(true, Ordering::SeqCst);
    t.check(2, VerifyOutcome::Pass).await;
    let sent: Vec<bool> = t
        .crawler
        .requests
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.or_fallback)
        .collect();
    assert_eq!(sent, [false, true]);
}

#[tokio::test]
async fn local_only_asks_no_peer_and_low_trust_peers_only_on_request() {
    let (high, high_count) = counting_listener().await;
    let (low, low_count) = counting_listener().await;
    let peers = format!(
        "{high} high {},{low} low",
        signing::encode_key(&random_key().verifying_key())
    );
    let local = IndexStub::start(vec![page("a.test", 1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;

    let response = node.search("q=x&local_only=true").await;
    assert_eq!(
        outcomes(&response),
        [PeerOutcome::NotAsked, PeerOutcome::NotAsked]
    );
    assert_eq!(urls(&response), ["http://a.test/1"]);
    assert_eq!(
        high_count.load(Ordering::SeqCst) + low_count.load(Ordering::SeqCst),
        0
    );

    let response = node.search("q=x").await;
    assert_eq!(response.peers[1].outcome, PeerOutcome::NotAsked);
    assert_eq!(response.peers[1].trust, Trust::Low);
    assert!(high_count.load(Ordering::SeqCst) >= 1);
    assert_eq!(low_count.load(Ordering::SeqCst), 0);

    node.search("q=x&low_trust=on").await;
    assert!(low_count.load(Ordering::SeqCst) >= 1);

    let defaults = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_LOCAL_ONLY", "true"),
    ])
    .await;
    let (high_before, low_before) = (
        high_count.load(Ordering::SeqCst),
        low_count.load(Ordering::SeqCst),
    );
    defaults.search("q=x&low_trust=on").await;
    assert_eq!(high_count.load(Ordering::SeqCst), high_before);
    assert_eq!(low_count.load(Ordering::SeqCst), low_before);
}

struct Refetch {
    node: Node,
    dir: tempfile::TempDir,
    peer: Node,
    peer_index: IndexStub,
    crawler: CrawlerStub,
    vars: Vec<(String, String)>,
}

impl Refetch {
    async fn start(extra: &[(&str, &str)]) -> Refetch {
        let peer_index = IndexStub::start((1..=3).map(|n| page("b.test", n)).collect()).await;
        let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
        let crawler = CrawlerStub::start().await;
        let local = IndexStub::start(vec![page("a.test", 1)]).await;
        let mut vars: Vec<(String, String)> = vec![
            ("MYRIAD_INDEX_URL".into(), local.url.clone()),
            ("MYRIAD_CRAWLER_URL".into(), crawler.url.clone()),
            ("MYRIAD_PEERS".into(), peer.entry("high", true)),
        ];
        vars.extend(
            extra
                .iter()
                .map(|(n, v)| ((*n).to_owned(), (*v).to_owned())),
        );
        let dir = tempfile::tempdir().unwrap();
        let node = Self::node(dir.path(), &vars).await;
        Refetch {
            node,
            dir,
            peer,
            peer_index,
            crawler,
            vars,
        }
    }

    async fn node(dir: &Path, vars: &[(String, String)]) -> Node {
        let vars: Vec<(&str, &str)> = vars.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        Node::start_in(dir, &vars).await
    }

    /// One query with a new text, so the cache never answers; waits for its check.
    async fn check(&self, n: usize, outcome: VerifyOutcome) {
        self.crawler.queue(outcome);
        let calls = self.crawler.calls();
        let response = self.node.search(&format!("q=check{n}")).await;
        assert_eq!(outcomes(&response), [PeerOutcome::Answered]);
        wait_for("verify call", || self.crawler.calls() > calls).await;
        // The outcome is applied after the crawler answers.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn a_fail_halves_the_weight_and_a_pass_doubles_it_up_to_the_cap() {
    let t = Refetch::start(&[]).await;
    let mut n = 0;
    for (outcome, expected) in [
        (VerifyOutcome::Fail, 0.5),
        (VerifyOutcome::Fail, 0.25),
        (VerifyOutcome::Pass, 0.5),
        (VerifyOutcome::Pass, 1.0),
        (VerifyOutcome::Pass, 1.0),
    ] {
        n += 1;
        t.check(n, outcome).await;
        assert_eq!(weight(&t.node, 0), expected, "after check {n}");
    }
    let requests = t.crawler.requests.lock().unwrap().clone();
    assert_eq!(requests[0].terms, "check1");
    assert!(requests.iter().all(|r| r.url.starts_with("http://b.test/")));
    assert_eq!(fails(&t.node, 0), 0, "a pass resets the fails in a row");

    let low = Refetch::start(&[("MYRIAD_RRF_WEIGHT_HIGH", "0.8")]).await;
    low.check(1, VerifyOutcome::Pass).await;
    assert_eq!(weight(&low.node, 0), 0.8);
}

#[tokio::test]
async fn unverifiable_leaves_the_count_and_samples_over_the_limit_are_skipped() {
    let t = Refetch::start(&[]).await;
    t.check(1, VerifyOutcome::Fail).await;
    t.check(2, VerifyOutcome::Fail).await;
    t.check(3, VerifyOutcome::Unverifiable).await;
    assert_eq!((weight(&t.node, 0), fails(&t.node, 0)), (0.25, 2));
    assert!(!is_suspended(&t.node.engine, 0));

    let limited = Refetch::start(&[("MYRIAD_REFETCH_PER_MIN", "1")]).await;
    limited.check(1, VerifyOutcome::Fail).await;
    limited.crawler.queue(VerifyOutcome::Fail);
    let response = limited.node.search("q=second").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Answered]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(limited.crawler.calls(), 1);
    assert_eq!(weight(&limited.node, 0), 0.5);
}

#[tokio::test]
async fn cached_answers_are_reused_and_not_sampled_again() {
    let t = Refetch::start(&[]).await;
    t.check(1, VerifyOutcome::Pass).await;
    let response = t.node.search("q=check1").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Answered]);
    assert_eq!(urls(&response).len(), 4);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(t.peer_index.searches.load(Ordering::SeqCst), 1);
    assert_eq!(t.crawler.calls(), 1);

    let uncached = Refetch::start(&[("MYRIAD_REMOTE_CACHE_TTL_SECS", "0")]).await;
    uncached.node.search("q=same").await;
    uncached.node.search("q=same").await;
    assert_eq!(uncached.peer_index.searches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn three_fails_suspend_the_peer_across_restarts_until_the_limit() {
    let t = Refetch::start(&[("MYRIAD_PEER_SUSPEND_SECS", "3")]).await;
    t.check(1, VerifyOutcome::Fail).await;
    t.check(2, VerifyOutcome::Fail).await;
    assert!(!t.node.engine.cache.lock().unwrap().is_empty());
    t.crawler.queue(VerifyOutcome::Fail);
    let calls = t.crawler.calls();
    t.node.search("q=check3").await;
    wait_for("suspension", || is_suspended(&t.node.engine, 0)).await;
    assert!(t.crawler.calls() > calls);
    assert!(
        t.node
            .engine
            .cache
            .lock()
            .unwrap()
            .keys()
            .all(|(_, peer, _)| *peer != 0)
    );
    let until = saved(t.dir.path())[&t.peer.federation]
        .suspended_until
        .unwrap();

    // Not asked, its cache is gone, and its own queries are refused.
    let searches = t.peer_index.searches.load(Ordering::SeqCst);
    let response = t.node.search("q=check1").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Suspended]);
    assert_eq!(urls(&response), ["http://a.test/1"]);
    assert_eq!(t.peer_index.searches.load(Ordering::SeqCst), searches);
    let response = post_federation(&t.node, fresh("x"), Some(&t.peer.engine.key)).await;
    assert_eq!(response.status(), 403);

    let Refetch {
        node, dir, vars, ..
    } = t;
    node.stop().await;
    let restarted = Refetch::node(dir.path(), &vars).await;
    assert_eq!(
        outcomes(&restarted.search("q=after-restart").await),
        [PeerOutcome::Suspended]
    );
    wait_for("suspension end", || unix_now() >= until).await;
    let response = restarted.search("q=after-limit").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Answered]);
    assert_eq!(weight(&restarted, 0), 1.0);
    assert_eq!(fails(&restarted, 0), 0);
}

async fn peer_states(node: &Node) -> Vec<PeerState> {
    node.get("/peers").await
}

#[tokio::test]
async fn a_fresh_engine_lists_every_configured_peer_at_its_trust_weight_without_an_outcome() {
    let pinned = signing::encode_key(&random_key().verifying_key());
    let peers = format!("http://127.0.0.1:1 high {pinned},http://127.0.0.1:2 low");
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_RRF_WEIGHT_HIGH", "2"),
        ("MYRIAD_RRF_WEIGHT_LOW", "0.25"),
    ])
    .await;

    let states = peer_states(&node).await;
    let fresh = |url: &str, trust, key: Option<&str>, weight| PeerState {
        url: url.into(),
        trust,
        key: key.map(str::to_owned),
        weight,
        suspended_until: None,
        last_outcome: None,
        last_outcome_at: None,
        last_filters: None,
        info: None,
        info_at: None,
        incompatible: None,
    };
    assert_eq!(
        states,
        [
            fresh("http://127.0.0.1:1", Trust::High, Some(&pinned), 2.0),
            fresh("http://127.0.0.1:2", Trust::Low, None, 0.25),
        ]
    );
    assert!(peer_states(&Node::start(&[]).await).await.is_empty());
}

#[tokio::test]
async fn peers_show_the_outcome_of_the_last_query_sent_and_when() {
    let peer_index = IndexStub::start(vec![page("b.test", 1)]).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let (dropping, _) = counting_listener().await;
    let slow_index = IndexStub::slow(vec![page("c.test", 1)], Duration::from_secs(3)).await;
    let slow = Node::start(&[("MYRIAD_INDEX_URL", &slow_index.url)]).await;
    let peers = [
        peer.entry("low", false),
        rogue_entry(&dropping, &random_key()),
        slow.entry("high", true),
    ]
    .join(",");
    let local = IndexStub::start(vec![]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_PEER_TIMEOUT_MS", "300"),
    ])
    .await;

    let before = unix_now();
    node.search("q=x&low_trust=on").await;
    let after = unix_now();
    let states = peer_states(&node).await;
    let last: Vec<Option<PeerOutcome>> = states.iter().map(|s| s.last_outcome).collect();
    assert_eq!(
        last,
        [
            Some(PeerOutcome::Answered),
            Some(PeerOutcome::Error),
            Some(PeerOutcome::Timeout),
        ]
    );
    for state in &states {
        let at = state.last_outcome_at.expect("time of the outcome");
        assert!(
            (before..=after).contains(&at),
            "{at} not in {before}..={after}"
        );
    }
    assert_eq!(
        states[0].key.as_deref(),
        Some(peer.engine.public_key.as_str()),
        "saved on first answer"
    );

    // A cached answer and backing-off peers send nothing, so the last outcomes stay.
    for state in node.engine.runtime.lock().unwrap().iter_mut() {
        state.last_outcome = Some((PeerOutcome::KeyMismatch, 1));
    }
    let response = node.search("q=x&low_trust=on").await;
    assert_eq!(
        outcomes(&response),
        [
            PeerOutcome::Answered,
            PeerOutcome::BackingOff,
            PeerOutcome::BackingOff,
        ]
    );
    for state in peer_states(&node).await {
        assert_eq!(state.last_outcome, Some(PeerOutcome::KeyMismatch));
        assert_eq!(state.last_outcome_at, Some(1));
    }
}

#[tokio::test]
async fn a_suspended_peer_shows_when_its_suspension_ends_and_its_current_weight() {
    let node = merging_node(&[]).await;
    let until = unix_now() + 600;
    {
        let mut saved = node.engine.saved.lock().unwrap();
        saved
            .entry("http://127.0.0.1:1".into())
            .or_default()
            .suspended_until = Some(until);
        saved
            .entry("http://127.0.0.1:2".into())
            .or_default()
            .suspended_until = Some(unix_now() - 1);
    }
    node.engine.runtime.lock().unwrap()[1].weight = 0.125;

    let states = peer_states(&node).await;
    assert_eq!(states[0].suspended_until, Some(until));
    assert_eq!(states[1].suspended_until, None, "suspension over");
    assert_eq!((states[0].weight, states[1].weight), (1.0, 0.125));
}

/// An index that answers only `/stats`.
async fn stats_index(pages: u64) -> String {
    let stats = move || async move {
        axum::Json(common::IndexStats {
            pages,
            free_bytes: None,
            filters: Vec::new(),
        })
    };
    serve(Router::new().route("/stats", axum::routing::get(stats))).await
}

/// A peer whose info names `claimed` as its key, signed by `signer`, answering the request's
/// nonce or, as a replayed answer would, another; 503 while `up` is false.
async fn info_peer(
    claimed: &SigningKey,
    signer: SigningKey,
    replayed: bool,
    up: Arc<AtomicBool>,
) -> String {
    let claimed = signing::encode_key(&claimed.verifying_key());
    let handler = move |body: Bytes| async move {
        if !up.load(Ordering::SeqCst) {
            return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let request: Stamp = serde_json::from_slice(&body).unwrap();
        let info = NodeInfo {
            nonce: if replayed {
                signing::nonce()
            } else {
                request.nonce
            },
            key: claimed,
            version: "forged".into(),
            ..NodeInfo::default()
        };
        let body = serde_json::to_vec(&info).unwrap();
        (keys::sign(&signer, &body), body).into_response()
    };
    serve(Router::new().route("/federation/info", post(handler))).await
}

#[tokio::test]
async fn peers_show_the_info_their_peers_sign_and_keep_it_while_they_are_down() {
    let host = FiltersStub::start().await;
    let index = stats_index(42).await;
    let subscriptions = host.entry("slop", "block");
    let peer = Node::start(&[
        ("MYRIAD_INDEX_URL", &index),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
    ])
    .await;
    let claimed = random_key();
    let up = Arc::new(AtomicBool::new(true));
    let forged = info_peer(&claimed, random_key(), false, up.clone()).await;
    let replayed = info_peer(&claimed, claimed.clone(), true, up.clone()).await;
    let flaky_key = random_key();
    let flaky = info_peer(&flaky_key, flaky_key.clone(), false, up.clone()).await;
    // Its index has no `/stats`, as before it had one.
    let unknown_index = IndexStub::start(vec![page("u.test", 1)]).await;
    let unknown = Node::start(&[("MYRIAD_INDEX_URL", &unknown_index.url)]).await;
    let misnamed = info_peer(&claimed, random_key(), false, up.clone()).await;
    let peers = [
        peer.entry("high", true),
        rogue_entry(&forged, &claimed),
        rogue_entry(&replayed, &claimed),
        unknown.entry("low", false),
        rogue_entry(&flaky, &flaky_key),
        format!("{misnamed} low"),
    ]
    .join(",");
    let own_index = IndexStub::start(Vec::new()).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &own_index.url),
        ("MYRIAD_PEERS", &peers),
    ])
    .await;

    let before = unix_now();
    refresh_info(&node.engine).await;
    let states = peer_states(&node).await;
    let info = states[0].info.clone().expect("the pinned peer's info");
    let slop = common::FilterInfo {
        name: "slop".into(),
        tier: common::Tier::Block,
        tone: None,
        title: None,
        description: None,
        criteria: None,
    };
    let expected = NodeInfo {
        nonce: info.nonce.clone(),
        key: peer.engine.public_key.clone(),
        protocol: common::signing::PROTOCOL,
        pages: Some(42),
        hosts: Vec::new(),
        filters_key: None,
        filters_url: None,
        subscribes: vec![slop],
        version: env!("CARGO_PKG_VERSION").into(),
        uptime_secs: info.uptime_secs,
        certificate: None,
    };
    assert_eq!(info, expected);
    assert!(states[0].info_at.is_some_and(|at| at >= before));
    assert_eq!(states[1].info, None, "not signed by the pinned key");
    assert_eq!(states[2].info, None, "an answer to another request");
    // A peer without a known key is asked too, by the key its answer is signed with.
    let info_of_unknown = states[3].info.as_ref().expect("the keyless peer's info");
    assert_eq!(info_of_unknown.key, unknown.engine.public_key);
    assert_eq!(info_of_unknown.pages, None, "its index has no /stats");
    assert_eq!(states[5].info, None, "names another key than its signer's");
    // Info polls are no queries: no outcome, and no key saved on first use.
    assert!(states.iter().all(|state| state.last_outcome.is_none()));
    assert_eq!(states[3].key, None);
    assert!(node.engine.saved.lock().unwrap().is_empty());

    // A peer that fails keeps its last info and its time.
    let (last, at) = (states[4].info.clone(), states[4].info_at);
    assert!(last.is_some());
    up.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    refresh_info(&node.engine).await;
    let states = peer_states(&node).await;
    assert_eq!((states[4].info.clone(), states[4].info_at), (last, at));
}

#[tokio::test]
async fn an_info_poll_waits_for_a_hung_peer_only_the_federation_timeout() {
    let hang = || async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        "late"
    };
    let hung = serve(Router::new().route("/federation/info", post(hang))).await;
    let peers = rogue_entry(&hung, &random_key());
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_FEDERATION_TIMEOUT_MS", "200"),
    ])
    .await;
    let started = Instant::now();
    refresh_info(&node.engine).await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(peer_states(&node).await[0].info, None);
}

/// A correctly signed peer whose `Myriad-Protocol` header is whatever `announce` holds, `None`
/// for no header, on its search and its info.
async fn versioned_peer(key: SigningKey, announce: Arc<Mutex<Option<&'static str>>>) -> String {
    let signer = key.clone();
    let announced = announce.clone();
    let search = move |body: Bytes| async move {
        let request: FederationRequest = serde_json::from_slice(&body).unwrap();
        let answer = FederationAnswer {
            nonce: request.nonce,
            results: vec![FederationResult {
                title: "versioned".into(),
                url: "http://versioned.test/1".into(),
                snippet: "s".into(),
                rank: 1,
            }],
            or_fallback: false,
            filters: None,
        };
        let body = serde_json::to_vec(&answer).unwrap();
        let [key, signature, _] = keys::sign(&signer, &body);
        let protocol = *announced.lock().unwrap();
        let protocol = protocol.map(|value| (signing::PROTOCOL_HEADER, value));
        (
            [key, signature],
            protocol.map(|(n, v)| [(n, v.to_owned())]),
            body,
        )
            .into_response()
    };
    let info = move |body: Bytes| async move {
        let stamp: Stamp = serde_json::from_slice(&body).unwrap();
        let info = NodeInfo {
            nonce: stamp.nonce,
            key: signing::encode_key(&key.verifying_key()),
            protocol: 2,
            version: "next".into(),
            ..NodeInfo::default()
        };
        let body = serde_json::to_vec(&info).unwrap();
        let [signed_key, signature, _] = keys::sign(&key, &body);
        let protocol = *announce.lock().unwrap();
        let protocol = protocol.map(|value| (signing::PROTOCOL_HEADER, value));
        (
            [signed_key, signature],
            protocol.map(|(n, v)| [(n, v.to_owned())]),
            body,
        )
            .into_response()
    };
    let router = Router::new()
        .route("/federation/search", post(search))
        .route("/federation/info", post(info));
    serve(router).await
}

#[tokio::test]
async fn a_peer_on_another_protocol_shows_as_incompatible_and_the_others_still_answer() {
    let honest_index = IndexStub::start(vec![page("honest.test", 1)]).await;
    let honest = Node::start(&[("MYRIAD_INDEX_URL", &honest_index.url)]).await;
    let announce = Arc::new(Mutex::new(Some("2")));
    let key = random_key();
    let next = versioned_peer(key.clone(), announce.clone()).await;
    // Low trust without a key: nothing may be saved from an incompatible answer.
    let peers = [honest.entry("high", true), format!("{next} low")].join(",");
    let local = IndexStub::start(vec![]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;
    let mixed = async |node: &Node| {
        let response = node.search("q=x&low_trust=on").await;
        (outcomes(&response), response)
    };

    // A peer announcing 2: not read, shown with what it announced; the other peer's page merges.
    let (outcomes, response) = mixed(&node).await;
    assert_eq!(outcomes, [PeerOutcome::Answered, PeerOutcome::Incompatible]);
    assert!(
        urls(&response)
            .iter()
            .all(|url| !url.contains("versioned.test"))
    );
    assert!(
        urls(&response)
            .iter()
            .any(|url| url.contains("honest.test"))
    );
    let states = peer_states(&node).await;
    assert_eq!(states[0].incompatible, None);
    assert_eq!(states[1].last_outcome, Some(PeerOutcome::Incompatible));
    assert_eq!(states[1].incompatible.as_deref(), Some("2"));
    assert_eq!(states[1].key, None, "no key is saved from it");
    assert!(node.engine.saved.lock().unwrap().is_empty());

    // No header at all is incompatible too, shown as `none`.
    *announce.lock().unwrap() = None;
    let (outcomes, _) = mixed(&node).await;
    assert_eq!(outcomes[1], PeerOutcome::Incompatible);
    assert_eq!(
        peer_states(&node).await[1].incompatible.as_deref(),
        Some("none")
    );

    // Once it announces 1 it answers, and the mark is gone.
    *announce.lock().unwrap() = Some("1");
    let (outcomes, response) = mixed(&node).await;
    assert_eq!(outcomes, [PeerOutcome::Answered, PeerOutcome::Answered]);
    assert!(
        urls(&response)
            .iter()
            .any(|url| url.contains("versioned.test"))
    );
    let state = peer_states(&node).await.remove(1);
    assert_eq!(
        (state.incompatible, state.last_outcome),
        (None, Some(PeerOutcome::Answered))
    );

    // The info poll finds it too, for a peer no search asks, and clears it when it matches.
    node.engine.runtime.lock().unwrap()[1].last_outcome = None;
    *announce.lock().unwrap() = Some("3");
    refresh_info(&node.engine).await;
    let state = peer_states(&node).await.remove(1);
    assert_eq!(state.last_outcome, Some(PeerOutcome::Incompatible));
    assert_eq!(state.incompatible.as_deref(), Some("3"));
    assert_eq!(state.info, None);
    *announce.lock().unwrap() = Some("1");
    refresh_info(&node.engine).await;
    let state = peer_states(&node).await.remove(1);
    assert_eq!((state.incompatible, state.last_outcome), (None, None));
    assert_eq!(
        state.info.map(|info| info.protocol),
        Some(2),
        "as announced in its body"
    );
}

#[tokio::test]
async fn a_status_without_the_header_is_not_incompatible_but_a_426_is() {
    let refuse = |status: u16| {
        let handler = move || async move { axum::http::StatusCode::from_u16(status).unwrap() };
        serve(Router::new().route("/federation/search", post(handler)))
    };
    let (bad_gateway, upgrade) = (refuse(502).await, refuse(426).await);
    let peers = [
        rogue_entry(&bad_gateway, &random_key()),
        rogue_entry(&upgrade, &random_key()),
    ]
    .join(",");
    let local = IndexStub::start(vec![page("local.test", 1)]).await;
    let node = Node::start(&[("MYRIAD_INDEX_URL", &local.url), ("MYRIAD_PEERS", &peers)]).await;
    let response = node.search("q=x").await;
    assert_eq!(
        outcomes(&response),
        [PeerOutcome::Error, PeerOutcome::Incompatible]
    );
}

/// What a recording peer reports on the filters it is sent.
#[derive(Clone, Copy)]
enum Reports {
    Applies,
    Skips(SkipReason),
    /// An earlier build: no report.
    Silent,
}

/// A peer that records each search request's filters and answers one page, signed by its key.
struct Recording {
    url: String,
    key: SigningKey,
    filters: Arc<Mutex<Vec<Option<SearchFilters>>>>,
    reports: Arc<Mutex<Reports>>,
}

impl Recording {
    async fn start() -> Recording {
        let key = random_key();
        let filters: Arc<Mutex<Vec<Option<SearchFilters>>>> = Arc::default();
        let reports = Arc::new(Mutex::new(Reports::Applies));
        let (signer, seen, mode) = (key.clone(), filters.clone(), reports.clone());
        let handler = move |body: Bytes| {
            let (signer, seen, mode) = (signer.clone(), seen.clone(), mode.clone());
            async move {
                let request: FederationRequest = serde_json::from_slice(&body).unwrap();
                let mode = *mode.lock().unwrap();
                let report = request.filters.as_ref().and_then(|named| match mode {
                    Reports::Applies => Some(FiltersReport {
                        applied: named.all().cloned().collect(),
                        skipped: Vec::new(),
                    }),
                    Reports::Skips(reason) => Some(FiltersReport {
                        applied: Vec::new(),
                        skipped: (named.all())
                            .map(|id| SkippedFilter {
                                id: id.clone(),
                                reason,
                            })
                            .collect(),
                    }),
                    Reports::Silent => None,
                });
                let answer = FederationAnswer {
                    nonce: request.nonce,
                    results: vec![FederationResult {
                        title: "recorded".into(),
                        url: "http://recorded.test/1".into(),
                        snippet: "s".into(),
                        rank: 1,
                    }],
                    or_fallback: false,
                    filters: report,
                };
                seen.lock().unwrap().push(request.filters);
                let body = serde_json::to_vec(&answer).unwrap();
                (keys::sign(&signer, &body), body).into_response()
            }
        };
        let url = serve(Router::new().route("/federation/search", post(handler))).await;
        Recording {
            url,
            key,
            filters,
            reports,
        }
    }

    fn entry(&self, trust: &str) -> String {
        match trust {
            "community" => format!("{} community", self.url),
            _ => rogue_entry(&self.url, &self.key).replace(" high ", &format!(" {trust} ")),
        }
    }

    fn sent(&self) -> Vec<Option<SearchFilters>> {
        self.filters.lock().unwrap().clone()
    }
}

fn filter_id(host: &FiltersStub, filter: &str) -> FilterId {
    FilterId {
        key: signing::encode_key(&host.key.verifying_key()),
        filter: filter.into(),
    }
}

fn filters(favor: Vec<FilterId>, disfavor: Vec<FilterId>) -> Option<SearchFilters> {
    Some(SearchFilters { favor, disfavor })
}

/// A node subscribed to `useful` (favor), `transphobic` (disfavor) and `friendly` (label), and
/// the four recording peers: high, low, a certified sibling and an uncertified one.
async fn sending_node() -> (Node, FiltersStub, [Recording; 4]) {
    let host = FiltersStub::start().await;
    for name in ["useful", "transphobic", "friendly"] {
        host.publish(name, Tier::Label, 1, &[]);
    }
    let subscriptions = [
        host.entry("useful", "favor"),
        host.entry("transphobic", "disfavor"),
        host.entry("friendly", "label"),
    ]
    .join(",");
    let peers = [
        Recording::start().await,
        Recording::start().await,
        Recording::start().await,
        Recording::start().await,
    ];
    let entries = [
        peers[0].entry("high"),
        peers[1].entry("low"),
        peers[2].entry("community"),
        peers[3].entry("community"),
    ]
    .join(",");
    let root = format!(
        "http://127.0.0.1:1 {}",
        signing::encode_key(&random_key().verifying_key())
    );
    let local = IndexStub::start(vec![page("local.test", 1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_PEERS", &entries),
        ("MYRIAD_ROOT", &root),
    ])
    .await;
    node.poll().await;
    set_certified(&node.engine, 2, Some(peers[2].key.verifying_key()));
    (node, host, peers)
}

#[tokio::test]
async fn only_high_trust_peers_receive_the_searchs_filters_and_report_on_them() {
    let (node, host, peers) = sending_node().await;
    let response = node.search("q=x&low_trust=on").await;
    assert_eq!(outcomes(&response), [PeerOutcome::Answered; 4]);
    let configured = filters(
        vec![filter_id(&host, "useful")],
        vec![filter_id(&host, "transphobic")],
    );
    assert_eq!(peers[0].sent(), std::slice::from_ref(&configured), "high");
    assert_eq!(peers[1].sent(), [None], "low, asked with low_trust on");
    assert_eq!(peers[2].sent(), [configured], "certified sibling");
    assert_eq!(peers[3].sent(), [None], "uncertified sibling");
    let applied = FiltersSummary {
        sent: 2,
        applied: Some(2),
        skipped: BTreeMap::new(),
    };
    let summaries: Vec<_> = response.peers.iter().map(|p| p.filters.clone()).collect();
    assert_eq!(
        summaries,
        [Some(applied.clone()), None, Some(applied), None]
    );
}

#[tokio::test]
async fn a_choice_is_sent_as_chosen_and_the_cache_keeps_answers_apart_by_the_filters_sent() {
    let (node, host, peers) = sending_node().await;
    let [high, low, ..] = &peers;
    let asked = |peer: &Recording| peer.sent().len();
    node.search("q=x&low_trust=on").await;
    node.search("q=x&low_trust=on").await;
    assert_eq!(
        (asked(high), asked(low)),
        (1, 1),
        "the second from the cache"
    );

    node.search("q=x&low_trust=on&favor=friendly&disfavor=useful")
        .await;
    let chosen = filters(
        vec![filter_id(&host, "friendly")],
        vec![filter_id(&host, "useful")],
    );
    assert_eq!(high.sent().last(), Some(&chosen));
    node.search("q=x&low_trust=on&favor=&disfavor=").await;
    assert_eq!(high.sent().last(), Some(&filters(vec![], vec![])));
    assert_eq!(asked(high), 3);
    // The low peer is sent no filters, so one answer serves every choice.
    assert_eq!(asked(low), 1);
    node.search("q=x&low_trust=on&disfavor=useful,friendly&favor=")
        .await;
    node.search("q=x&low_trust=on&favor=&disfavor=friendly,useful")
        .await;
    assert_eq!(
        asked(high),
        4,
        "the order of the filters makes no other key"
    );
}

#[tokio::test]
async fn a_users_own_trusted_filter_is_sent_and_an_outside_or_paused_one_never() {
    let host = FiltersStub::start().await;
    host.publish("extra", Tier::Label, 1, &[]);
    let outside = FiltersStub::start().await;
    outside.publish("o1", Tier::Label, 1, &[]);
    let high = Recording::start().await;
    let local = IndexStub::start(vec![page("local.test", 1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &high.entry("high")),
        ("MYRIAD_HOSTED_FILTERS_URL", &host.url),
    ])
    .await;
    // The node's own filters service: its key is trusted at its hosted URL.
    *node.engine.hosted.lock().unwrap() = Some(common::FilterIndex {
        host_key: signing::encode_key(&host.key.verifying_key()),
        day: common::today(),
        filters: Vec::new(),
        signature: String::new(),
    });
    register_user(&node, "alice", &login_secret()).await;
    for (stub, name) in [(&host, "extra"), (&outside, "o1")] {
        let body = serde_json::json!({
            "user": "alice",
            "url": format!("{}/filters/{name}", stub.url),
            "key": signing::encode_key(&stub.key.verifying_key()),
        });
        let response = node.post("/users/subscriptions", body).await;
        assert_eq!(response.status(), 204, "{name}");
    }
    let mine = crate::user_filters::of(&node.engine, "alice");
    assert_eq!(
        mine.iter()
            .map(|l| (l.outside, l.paused))
            .collect::<Vec<_>>(),
        [(false, None), (true, None)],
        "both applied for her, one from outside"
    );

    node.search("q=a&user=alice&favor=extra,o1").await;
    let extra = filter_id(&host, "extra");
    assert_eq!(high.sent(), [filters(vec![extra], vec![])]);
    // Without a choice a user's filters do not act, so none are sent.
    node.search("q=b&user=alice").await;
    assert_eq!(high.sent().last(), Some(&filters(vec![], vec![])));

    // The host is no longer trusted: her filter is paused and no longer sendable.
    *node.engine.hosted.lock().unwrap() = None;
    assert!(crate::user_filters::sendable(&node.engine, "alice").is_empty());
    node.search("q=c&user=alice&favor=o1").await;
    assert_eq!(high.sent().last(), Some(&filters(vec![], vec![])));
}

#[tokio::test]
async fn temporary_skips_are_not_cached_and_peers_show_counts_only() {
    let (node, _host, peers) = sending_node().await;
    let high = &peers[0];
    *high.reports.lock().unwrap() = Reports::Skips(SkipReason::RateLimit);
    let response = node.search("q=r").await;
    let limited = FiltersSummary {
        sent: 2,
        applied: Some(0),
        skipped: BTreeMap::from([(SkipReason::RateLimit, 2)]),
    };
    assert_eq!(response.peers[0].filters, Some(limited.clone()));
    node.search("q=r").await;
    assert_eq!(high.sent().len(), 2, "not cached");

    *high.reports.lock().unwrap() = Reports::Applies;
    node.search("q=r").await;
    let response = node.search("q=r").await;
    assert_eq!(high.sent().len(), 3, "cached once all applied");
    let applied = response.peers[0].filters.clone().unwrap();
    assert_eq!((applied.applied, applied.skipped.len()), (Some(2), 0));

    // An earlier build reports nothing: "not reported".
    *high.reports.lock().unwrap() = Reports::Silent;
    let response = node.search("q=s").await;
    let silent = response.peers[0].filters.clone().unwrap();
    assert_eq!((silent.sent, silent.applied), (2, None));

    // `/peers` keeps the last summary per peer, never a filter's name.
    let states: serde_json::Value = node.get("/peers").await;
    assert_eq!(states[0]["last_filters"], serde_json::json!({ "sent": 2 }));
    let text = states.to_string();
    for name in ["useful", "transphobic"] {
        assert!(!text.contains(name), "{text}");
    }
}

#[test]
fn a_peers_report_counts_only_filters_it_was_sent_and_each_once() {
    let id = |filter: &str| FilterId {
        key: "K".into(),
        filter: filter.into(),
    };
    let sent = SearchFilters {
        favor: vec![id("a"), id("b")],
        disfavor: vec![id("c")],
    };
    let report = FiltersReport {
        applied: vec![id("a"), id("a"), id("zzz")],
        skipped: vec![
            SkippedFilter {
                id: id("b"),
                reason: SkipReason::Fetching,
            },
            SkippedFilter {
                id: id("a"),
                reason: SkipReason::RateLimit,
            },
        ],
    };
    let summary = super::fan_out::summary(&sent, Some(&report));
    assert_eq!(summary.sent, 3);
    assert_eq!(summary.applied, Some(1));
    assert_eq!(summary.skipped, BTreeMap::from([(SkipReason::Fetching, 1)]));
}
