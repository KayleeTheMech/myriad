use std::collections::BTreeSet;

use ed25519_dalek::SigningKey;
use serde_json::json;

use common::shares::{CrawlOffer, CrawlShare, OfferAnswer};
use common::{Stamp, signing};

use super::split::{Claimant, owner, share_of, site_score};
use super::*;
use crate::keys;
use crate::testutil::*;

fn offer(seeds: &[String], bandwidth: u64) -> CrawlOffer {
    CrawlOffer {
        seeds: seeds.to_vec(),
        site_hops: Some(1),
        bandwidth_kib_per_sec: bandwidth,
        max_index_pages: None,
    }
}

fn sites(range: std::ops::Range<usize>) -> Vec<String> {
    range.map(|n| format!("https://s{n}.test/")).collect()
}

/// Each node's share among `nodes` (key, offer).
fn shares(nodes: &[(&str, &CrawlOffer)]) -> Vec<CrawlShare> {
    let claimants: Vec<Claimant> = nodes
        .iter()
        .map(|(key, offer)| Claimant { key, offer })
        .collect();
    nodes
        .iter()
        .map(|(key, _)| share_of(key, &claimants))
        .collect()
}

fn owned(share: &CrawlShare) -> BTreeSet<String> {
    let sites = share.seeds.iter();
    sites.filter_map(|s| common::shares::site_of(s)).collect()
}

#[test]
fn every_node_computes_the_same_split_whatever_the_order() {
    let (a, b, c) = (
        offer(&sites(0..200), 256),
        offer(&sites(100..300), 512),
        offer(&sites(150..250), 64),
    );
    let forward = shares(&[("ka", &a), ("kb", &b), ("kc", &c)]);
    let backward = shares(&[("kc", &c), ("kb", &b), ("ka", &a)]);
    assert_eq!(forward[0], backward[2]);
    assert_eq!(forward[1], backward[1]);
    assert_eq!(forward[2], backward[0]);
    // Every site has exactly one owner, and the others see it as elsewhere.
    let all: BTreeSet<String> = (0..300).map(|n| format!("s{n}.test")).collect();
    let mut seen = BTreeSet::new();
    for share in &forward {
        let mine = owned(share);
        assert!(seen.is_disjoint(&mine));
        seen.extend(mine.iter().cloned());
        let elsewhere: BTreeSet<String> = share.elsewhere.iter().cloned().collect();
        assert!(elsewhere.is_disjoint(&mine));
        assert_eq!(&mine | &elsewhere, all);
        assert_eq!(share.nodes, ["ka", "kb", "kc"]);
    }
    assert_eq!(seen, all);
}

#[test]
fn shared_sites_follow_bandwidth_and_lone_claims_stay() {
    let shared = sites(0..2000);
    let (slow, fast) = (offer(&shared, 64), offer(&shared, 9 * 64));
    let split = shares(&[("slow", &slow), ("fast", &fast)]);
    let fast_sites = owned(&split[1]).len();
    assert!((1700..=1950).contains(&fast_sites), "{fast_sites} of 2000");
    assert_eq!(owned(&split[0]).len() + fast_sites, 2000);
    // A site only one node offered stays with it, whatever the other's bandwidth.
    let mut lone = sites(0..50);
    lone.push("https://journal.test/".into());
    let split = shares(&[("slow", &offer(&lone, 1)), ("fast", &fast)]);
    assert!(owned(&split[0]).contains("journal.test"));
    assert!(split[1].elsewhere.contains(&"journal.test".to_owned()));
}

#[test]
fn a_departed_nodes_sites_move_and_no_other_site_does() {
    let shared = sites(0..300);
    let (a, b, c) = (
        offer(&shared, 256),
        offer(&shared, 256),
        offer(&shared, 256),
    );
    let before = shares(&[("ka", &a), ("kb", &b), ("kc", &c)]);
    let after = shares(&[("ka", &a), ("kb", &b)]);
    assert!(!owned(&before[2]).is_empty());
    assert!(owned(&before[0]).is_subset(&owned(&after[0])));
    assert!(owned(&before[1]).is_subset(&owned(&after[1])));
    assert_eq!(owned(&after[0]).len() + owned(&after[1]).len(), 300);
    assert!(after.iter().all(|share| share.nodes == ["ka", "kb"]));
}

#[test]
fn equal_scores_go_to_the_smaller_key_and_scores_need_no_view() {
    let scored = [(5, "kb"), (5, "ka"), (3, "kc")];
    assert_eq!(owner(scored.into_iter()), Some("ka"));
    assert_eq!(owner(scored.into_iter().rev()), Some("ka"));
    assert_eq!(owner([(7, "kz"), (5, "ka")].into_iter()), Some("kz"));
    assert_eq!(owner(std::iter::empty()), None);
    // A score depends on site, key and bandwidth only.
    assert_eq!(
        site_score("s1.test", "ka", 256),
        site_score("s1.test", "ka", 256)
    );
    assert_ne!(
        site_score("s1.test", "ka", 256),
        site_score("s2.test", "ka", 256)
    );
}

#[test]
fn different_views_may_crawl_a_site_twice_but_never_drop_one() {
    // A trusts B and C; B and C do not trust each other.
    let shared = sites(0..300);
    let (a, b, c) = (
        offer(&shared, 128),
        offer(&shared, 512),
        offer(&shared, 256),
    );
    let claims = |own: &str, view: &[(&str, &CrawlOffer)]| {
        let claimants: Vec<Claimant> = view
            .iter()
            .map(|(key, offer)| Claimant { key, offer })
            .collect();
        owned(&share_of(own, &claimants))
    };
    let crawled = &(&claims("ka", &[("ka", &a), ("kb", &b), ("kc", &c)])
        | &claims("kb", &[("ka", &a), ("kb", &b)]))
        | &claims("kc", &[("ka", &a), ("kc", &c)]);
    assert_eq!(crawled.len(), 300);
}

#[test]
fn the_owner_takes_every_claimants_seeds_of_its_sites() {
    let a = offer(&["https://de.wikipedia.org/wiki/Hauptseite".into()], 256);
    let b = offer(
        &[
            "https://de.wikipedia.org/wiki/Berlin".into(),
            "https://www.reddit.com/".into(),
        ],
        256,
    );
    let split = shares(&[("ka", &a), ("kb", &b)]);
    let wikipedia = if owned(&split[0]).contains("de.wikipedia.org") {
        &split[0]
    } else {
        &split[1]
    };
    let seeds: Vec<&str> = wikipedia
        .seeds
        .iter()
        .map(String::as_str)
        .filter(|s| s.contains("wikipedia"))
        .collect();
    assert_eq!(
        seeds,
        [
            "https://de.wikipedia.org/wiki/Berlin",
            "https://de.wikipedia.org/wiki/Hauptseite"
        ]
    );
    assert!(owned(&split[1]).contains("reddit.com"));
}

const NO_INDEX: (&str, &str) = ("MYRIAD_INDEX_URL", "http://127.0.0.1:1");

/// Nodes A and B, each with the other as a peer of the given trust, pinned.
async fn pair(a_trusts_b: &str, b_trusts_a: &str) -> (Node, Node, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let b_key = signing::load_or_create(&dir.path().join("node.key")).unwrap();
    let b_addr = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let b_entry = format!(
        "http://{b_addr} {a_trusts_b} {}",
        signing::encode_key(&b_key.verifying_key())
    );
    let a = Node::start(&[NO_INDEX, ("MYRIAD_PEERS", &b_entry)]).await;
    let a_entry = a.entry(b_trusts_a, true);
    let vars = [NO_INDEX, ("MYRIAD_PEERS", a_entry.as_str())];
    let b = Node::start_on(&b_addr.to_string(), dir.path(), &vars).await;
    (a, b, dir)
}

/// Posts `offer`, waiting out the 429 of a split made less than a second ago.
async fn post_share(node: &Node, offer: &CrawlOffer) -> CrawlShare {
    let mut response = node.post("/crawl/share", json!(offer)).await;
    if response.status() == 429 {
        tokio::time::sleep(MIN_RECOMPUTE).await;
        response = node.post("/crawl/share", json!(offer)).await;
    }
    assert_eq!(response.status(), 200);
    response.json().await.unwrap()
}

async fn ask_offer(node: &Node, signer: Option<&SigningKey>) -> reqwest::Response {
    let body = serde_json::to_vec(&Stamp {
        sent_at: peers::unix_now(),
        nonce: signing::nonce(),
        to: None,
    })
    .unwrap();
    let mut request = reqwest::Client::new()
        .post(format!("{}/federation/crawl-offer", node.federation))
        .header("content-type", "application/json")
        .header(signing::PROTOCOL_HEADER, signing::PROTOCOL)
        .body(body.clone());
    if let Some(key) = signer {
        for (name, value) in keys::sign(key, &body) {
            request = request.header(name, value);
        }
    }
    request.send().await.unwrap()
}

#[tokio::test]
async fn the_offer_route_answers_high_trust_peers_only_and_others_like_an_unknown_key() {
    let high = Node::start(&[NO_INDEX]).await;
    let low = Node::start(&[NO_INDEX]).await;
    let peers = [high.entry("high", true), low.entry("low", true)].join(",");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_PEERS", &peers)]).await;

    // Before the crawler posts, a high-trust peer learns that the node takes no part.
    let response = ask_offer(&node, Some(&high.engine.key)).await;
    assert_eq!(response.status(), 200);
    let answer: OfferAnswer = response.json().await.unwrap();
    assert_eq!(answer.offer, None);

    let own = offer(&sites(0..3), 256);
    post_share(&node, &own).await;
    let response = ask_offer(&node, Some(&high.engine.key)).await;
    assert_eq!(response.status(), 200);
    let headers = response.headers().clone();
    let body = response.bytes().await.unwrap();
    assert_eq!(
        keys::signed_by(&headers, &body),
        Some(node.engine.key.verifying_key())
    );
    let answer: OfferAnswer = serde_json::from_slice(&body).unwrap();
    assert_eq!(answer.key, node.engine.public_key);
    assert_eq!(answer.offer, Some(own));

    // A low-trust peer and an unknown key get the same refusal; unsigned is admission's 401.
    let mut refusals = Vec::new();
    for signer in [&low.engine.key, &random_key()] {
        let response = ask_offer(&node, Some(signer)).await;
        refusals.push((response.status().as_u16(), response.bytes().await.unwrap()));
    }
    assert_eq!(refusals[0], (403, Default::default()));
    assert_eq!(refusals[0], refusals[1]);
    assert_eq!(ask_offer(&node, None).await.status(), 401);
}

#[tokio::test]
async fn a_community_peer_is_answered_while_its_certificate_holds() {
    let member = Node::start(&[NO_INDEX]).await;
    let root = format!(
        "http://127.0.0.1:1 {}",
        signing::encode_key(&random_key().verifying_key())
    );
    let entry = member.entry("community", false);
    let node = Node::start(&[NO_INDEX, ("MYRIAD_PEERS", &entry), ("MYRIAD_ROOT", &root)]).await;
    let status = async || {
        let response = ask_offer(&node, Some(&member.engine.key)).await;
        response.status().as_u16()
    };
    assert_eq!(status().await, 403);
    let key = member.engine.key.verifying_key();
    peers::set_certified(&node.engine, 0, Some(key));
    assert_eq!(status().await, 200);
    peers::set_certified(&node.engine, 0, None);
    assert_eq!(status().await, 403);
}

#[tokio::test]
async fn mutual_high_trust_nodes_split_and_take_over_a_departed_nodes_sites() {
    let (a, b, _dir) = pair("high", "high").await;
    let shared = sites(0..40);
    let only_b = "https://reddit.com/".to_owned();
    let mut b_seeds = shared.clone();
    b_seeds.push(only_b.clone());
    post_share(&a, &offer(&shared, 256)).await;
    post_share(&b, &offer(&b_seeds, 256)).await;
    exchange(&a.engine).await;
    exchange(&b.engine).await;

    let share_a = post_share(&a, &offer(&shared, 256)).await;
    let share_b = post_share(&b, &offer(&b_seeds, 256)).await;
    let keys = BTreeSet::from([a.engine.public_key.clone(), b.engine.public_key.clone()]);
    assert_eq!(share_a.nodes, keys.iter().cloned().collect::<Vec<_>>());
    assert_eq!(share_b.nodes, share_a.nodes);
    let (owned_a, owned_b) = (owned(&share_a), owned(&share_b));
    assert!(owned_a.is_disjoint(&owned_b));
    assert_eq!(owned_a.len() + owned_b.len(), 41);
    assert!(!owned_a.is_empty() && owned_b.contains("reddit.com"));
    assert!(share_a.elsewhere.contains(&"reddit.com".to_owned()));

    // B's offer stops being renewed: once it expires, A takes every site it offered.
    let old = peers::unix_now() - OFFER_TTL_SECS;
    a.engine
        .shares
        .lock()
        .unwrap()
        .peers
        .values_mut()
        .for_each(|held| held.1 = old);
    let share_a = post_share(&a, &offer(&shared, 256)).await;
    assert_eq!(owned(&share_a).len(), 40);
    assert!(share_a.elsewhere.is_empty());
    assert_eq!(share_a.nodes, std::slice::from_ref(&a.engine.public_key));

    // B withdraws: its own offer expires, and A's next round drops B's held offer.
    exchange(&a.engine).await;
    assert_eq!(a.engine.shares.lock().unwrap().peers.len(), 1);
    b.engine.shares.lock().unwrap().own.as_mut().unwrap().1 = old;
    exchange(&a.engine).await;
    assert!(a.engine.shares.lock().unwrap().peers.is_empty());
}

#[tokio::test]
async fn one_sided_trust_moves_no_offers() {
    // A holds B high; B holds A low, so B refuses A, and B never asks A.
    let (a, b, _dir) = pair("high", "low").await;
    post_share(&a, &offer(&sites(0..10), 256)).await;
    post_share(&b, &offer(&sites(0..10), 256)).await;
    exchange(&a.engine).await;
    exchange(&b.engine).await;
    assert!(a.engine.shares.lock().unwrap().peers.is_empty());
    assert!(b.engine.shares.lock().unwrap().peers.is_empty());
    let share_a = post_share(&a, &offer(&sites(0..10), 256)).await;
    assert_eq!(owned(&share_a).len(), 10);
    assert_eq!(share_a.nodes, std::slice::from_ref(&a.engine.public_key));
}

#[tokio::test]
async fn a_pinned_high_peer_whose_key_the_root_revoked_takes_no_part_in_the_split() {
    let revoked = Node::start(&[NO_INDEX]).await;
    let kept = Node::start(&[NO_INDEX]).await;
    let peers = [revoked.entry("high", true), kept.entry("high", true)].join(",");
    let root = format!(
        "http://127.0.0.1:1 {}",
        signing::encode_key(&random_key().verifying_key())
    );
    let node = Node::start(&[NO_INDEX, ("MYRIAD_PEERS", &peers), ("MYRIAD_ROOT", &root)]).await;
    let (own, theirs) = (offer(&sites(0..20), 256), offer(&sites(0..20), 256));
    post_share(&node, &own).await;
    let now = peers::unix_now();
    for peer in [&revoked, &kept] {
        let held = (theirs.clone(), now);
        let key = peer.engine.public_key.clone();
        node.engine.shares.lock().unwrap().peers.insert(key, held);
    }

    let mut both = vec![
        node.engine.public_key.clone(),
        revoked.engine.public_key.clone(),
        kept.engine.public_key.clone(),
    ];
    both.sort();
    assert_eq!(post_share(&node, &own).await.nodes, both);

    node.engine
        .revocations
        .lock()
        .unwrap()
        .keys
        .insert(revoked.engine.public_key.clone());
    let mut rest = vec![
        node.engine.public_key.clone(),
        kept.engine.public_key.clone(),
    ];
    rest.sort();
    assert_eq!(post_share(&node, &own).await.nodes, rest);
    assert_eq!(
        ask_offer(&node, Some(&revoked.engine.key)).await.status(),
        403
    );
    assert_eq!(ask_offer(&node, Some(&kept.engine.key)).await.status(), 200);
    // The pin still holds for everything else.
    assert_eq!(peers::high_trust_now(&node.engine).len(), 2);
    // Logged once: a second split does not add the key again.
    assert_eq!(node.engine.shares.lock().unwrap().revoked_logged.len(), 1);
}

#[tokio::test]
async fn the_crawler_gets_400_for_an_offer_out_of_bounds_and_nothing_is_kept() {
    let node = Node::start(&[NO_INDEX]).await;
    let bad = offer(&["file:///etc/passwd".into()], 256);
    let response = node.post("/crawl/share", json!(bad)).await;
    assert_eq!(response.status(), 400);
    assert!(own_offer(&node.engine, peers::unix_now()).is_none());
    // Its own offer alone: every seed is its own.
    let share = post_share(&node, &offer(&sites(0..5), 256)).await;
    assert_eq!(share.seeds, sites(0..5));
    assert_eq!(share.nodes, std::slice::from_ref(&node.engine.public_key));
}

#[tokio::test]
async fn an_unchanged_set_of_offers_is_answered_from_the_kept_split_and_a_changed_one_at_most_once_a_second()
 {
    let node = Node::start(&[NO_INDEX]).await;
    let first = post_share(&node, &offer(&sites(0..5), 256)).await;
    // The same offer again, as every round: no new split, so never throttled.
    for _ in 0..3 {
        assert_eq!(post_share(&node, &offer(&sites(0..5), 256)).await, first);
    }
    let changed = offer(&sites(0..6), 256);
    let response = node.post("/crawl/share", json!(changed)).await;
    assert_eq!(response.status(), 429);
    assert_eq!(response.headers()["retry-after"], "1");
    tokio::time::sleep(MIN_RECOMPUTE).await;
    assert_eq!(post_share(&node, &changed).await.seeds, sites(0..6));
}

#[tokio::test]
async fn crawl_share_is_refused_for_a_foreign_host_and_a_cross_site_request() {
    let node = Node::start(&[NO_INDEX]).await;
    let post = |name: &'static str, value: &'static str| {
        let request = reqwest::Client::new()
            .post(format!("{}/crawl/share", node.user))
            .header(name, value)
            .json(&json!(offer(&sites(0..2), 256)));
        async move { request.send().await.unwrap().status().as_u16() }
    };
    assert_eq!(post("host", "evil.example").await, 421);
    assert_eq!(post("sec-fetch-site", "cross-site").await, 403);
    assert!(own_offer(&node.engine, peers::unix_now()).is_none());
}

fn json_size(share: &CrawlShare) -> usize {
    serde_json::to_vec(share).unwrap().len()
}

#[test]
fn a_share_over_its_bound_loses_the_sites_crawled_elsewhere_from_the_end_first() {
    let share = CrawlShare {
        seeds: sites(0..10),
        elsewhere: (0..100).map(|n| format!("e{n:03}.test")).collect(),
        nodes: vec!["ka".into()],
    };
    let whole = json_size(&share);
    let fitted = fit(share.clone(), whole);
    assert_eq!((fitted.share.clone(), fitted.trimmed), (share.clone(), 0));
    assert!(!fitted.withheld);

    let seeds_only = json_size(&CrawlShare {
        elsewhere: Vec::new(),
        ..share.clone()
    });
    for cap in [whole - 1, whole - 200, seeds_only + 100, seeds_only] {
        let fitted = fit(share.clone(), cap);
        assert!(!fitted.withheld, "{cap}");
        assert!(json_size(&fitted.share) <= cap, "{cap}");
        assert_eq!(fitted.share.seeds, share.seeds);
        assert_eq!(fitted.share.nodes, share.nodes);
        // The longest sorted prefix that fits.
        let kept = fitted.share.elsewhere.len();
        assert_eq!(fitted.share.elsewhere, share.elsewhere[..kept]);
        assert_eq!(fitted.trimmed, 100 - kept, "{cap}");
        assert!(kept < 100, "{cap}");
        let one_more = CrawlShare {
            elsewhere: share.elsewhere[..=kept].to_vec(),
            ..share.clone()
        };
        assert!(json_size(&one_more) > cap, "{cap}");
    }
    // The seeds alone over the bound: nothing is delivered.
    let fitted = fit(share, seeds_only - 1);
    assert!(fitted.withheld);
    assert_eq!(fitted.share, CrawlShare::default());
}

/// Node A with one high-trust peer `peer`, and offers held for both: A's of `sites(0..200)` and
/// ten sites only A offers at the lowest bandwidth, the peer's of `sites(0..200)` at the highest, so
/// the peer owns most of the shared sites.
async fn node_with_a_faster_peer() -> (Node, SigningKey, String) {
    let peer = random_key();
    let peer_key = signing::encode_key(&peer.verifying_key());
    let entry = format!("http://127.0.0.1:1 high {peer_key}");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_PEERS", &entry)]).await;
    let mut mine = sites(0..200);
    mine.extend(sites(1000..1010));
    let now = peers::unix_now();
    {
        let mut held = node.engine.shares.lock().unwrap();
        held.own = Some((offer(&mine, 1), now));
        held.peers
            .insert(peer_key.clone(), (offer(&sites(0..200), 64 * 64), now));
    }
    (node, peer, peer_key)
}

/// Forgets the kept split, so the same offers are split again.
fn split_again(node: &Node) {
    let mut held = node.engine.shares.lock().unwrap();
    held.split = None;
    held.split_started = None;
}

#[tokio::test]
async fn the_answer_to_the_crawler_stays_within_the_bound_trimming_elsewhere_first_then_withholding_the_offer()
 {
    let (node, peer, _) = node_with_a_faster_peer().await;
    let now = peers::unix_now();
    let whole = share_within(&node.engine, now, usize::MAX).await.unwrap();
    assert!(
        whole.seeds.len() >= 10 && whole.elsewhere.len() > 150,
        "{whole:?}"
    );
    let seeds_only = json_size(&CrawlShare {
        elsewhere: Vec::new(),
        ..whole.clone()
    });
    assert!(offered(&node.engine, now).is_some());

    // Room for the seeds and some of the sites elsewhere: the others are left out from the end.
    split_again(&node);
    let cap = seeds_only + 400;
    let cut = share_within(&node.engine, now, cap).await.unwrap();
    assert_eq!(cut.seeds, whole.seeds);
    assert_eq!(cut.nodes, whole.nodes);
    let kept = cut.elsewhere.len();
    assert!(0 < kept && kept < whole.elsewhere.len(), "{kept}");
    assert_eq!(cut.elsewhere, whole.elsewhere[..kept]);
    assert!(json_size(&cut) <= cap);
    assert!(offered(&node.engine, now).is_some(), "still offered");

    // The seeds alone over the bound: the crawler gets nothing and the peers are told this node
    // offers nothing, so they take its sites.
    split_again(&node);
    let none = share_within(&node.engine, now, seeds_only - 1)
        .await
        .unwrap();
    assert_eq!(none, CrawlShare::default());
    assert!(offered(&node.engine, now).is_none());
    assert!(
        own_offer(&node.engine, now).is_some(),
        "the crawler's offer is kept"
    );
    let body = ask_offer(&node, Some(&peer))
        .await
        .json::<OfferAnswer>()
        .await;
    assert_eq!(body.unwrap().offer, None);
    // A kept split is not computed again, and stays withheld.
    let again = share_within(&node.engine, now, seeds_only - 1)
        .await
        .unwrap();
    assert_eq!(again, CrawlShare::default());
    assert!(offered(&node.engine, now).is_none());

    // Offers that fit again are offered again.
    split_again(&node);
    let back = share_within(&node.engine, now, usize::MAX).await.unwrap();
    assert_eq!(back, whole);
    assert!(offered(&node.engine, now).is_some());
}

#[tokio::test]
async fn more_seeds_than_the_crawler_reads_are_withheld_and_come_back_as_offers_shrink() {
    use common::shares::{MAX_SEED_BYTES, MAX_SHARED_SEEDS};

    let peers: Vec<SigningKey> = (0..9).map(|_| random_key()).collect();
    let entries: Vec<String> = peers
        .iter()
        .enumerate()
        .map(|(i, key)| {
            let key = signing::encode_key(&key.verifying_key());
            format!("http://127.0.0.1:{} high {key}", i + 1)
        })
        .collect();
    let node = Node::start(&[NO_INDEX, ("MYRIAD_PEERS", &entries.join(","))]).await;
    // Every claimant offers the same 1,000 sites with a maximal seed each: whoever owns a site
    // gets every claimant's seed of it, and this node, at the highest bandwidth, owns nearly all.
    let maximal = |claimant: usize| -> Vec<String> {
        (0..MAX_SHARED_SEEDS)
            .map(|n| {
                let head = format!("https://s{n}.test/c{claimant}-");
                format!("{head}{}", "x".repeat(MAX_SEED_BYTES - head.len()))
            })
            .collect()
    };
    let now = peers::unix_now();
    let mine = offer(&maximal(0), 64 * 64);
    post_share(&node, &mine).await;
    {
        let mut held = node.engine.shares.lock().unwrap();
        for (i, key) in peers.iter().enumerate() {
            let key = signing::encode_key(&key.verifying_key());
            held.peers.insert(key, (offer(&maximal(i + 1), 1), now));
        }
    }

    // Ten full offers: about 20 MB of seeds against the 16 MB a crawler reads.
    let share = post_share(&node, &mine).await;
    assert_eq!(share, CrawlShare::default());
    assert!(offered(&node.engine, now).is_none());
    let body = ask_offer(&node, Some(&peers[0])).await;
    assert_eq!(body.json::<OfferAnswer>().await.unwrap().offer, None);

    // Four peers' offers gone: five full offers fit, and the offer is made again.
    {
        let mut held = node.engine.shares.lock().unwrap();
        let drop: Vec<String> = held.peers.keys().take(4).cloned().collect();
        for key in drop {
            held.peers.remove(&key);
        }
    }
    let share = post_share(&node, &mine).await;
    assert_eq!(share.nodes.len(), 6);
    assert!(share.seeds.len() > 5_000, "{}", share.seeds.len());
    assert!(json_size(&share) <= common::shares::MAX_SHARE_BYTES);
    assert!(offered(&node.engine, now).is_some());
}
