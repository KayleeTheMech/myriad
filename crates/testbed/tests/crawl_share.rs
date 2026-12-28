//! Shared crawl responsibility between the three running nodes (D0033,
//! `docs/design-crawl-shares.md`). The test stands in for the crawlers: it posts each node's
//! offer to its engine's `POST /crawl/share`, as a crawler with `MYRIAD_SHARED_SEEDS` does, and
//! compose's crawlers send none. Run by `make feature-test`.
//!
//! Node 1 trusts 2 high and 3 low, node 2 trusts 1 and 3 high, node 3 trusts both low: only 1
//! and 2 hold each other high, so only they split. Node 3 refuses node 2's requests, and node 1
//! never asks node 3.

mod support;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use common::shares::{CrawlOffer, CrawlShare, ROUND_SECS, site_of};

use support::{client, node};

/// First exchange: up to two rounds after the offers, plus a margin.
const SPLIT_TIMEOUT: Duration = Duration::from_secs(4 * ROUND_SECS);
/// A node that stops offering: its own offer expires after three rounds, its peers drop it at
/// their next round.
const DROP_TIMEOUT: Duration = Duration::from_secs(7 * ROUND_SECS);
const REPOST: Duration = Duration::from_secs(5);

fn public_key(number: u16) -> String {
    let path = format!(
        "{}/../../keys/node-{number}.pub",
        env!("CARGO_MANIFEST_DIR")
    );
    let key = std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("{path}: {err}"));
    key.trim().to_owned()
}

/// Sites no compose host serves, so nothing is crawled even if a crawler took them.
fn seeds(names: &[&str]) -> Vec<String> {
    names
        .iter()
        .map(|name| format!("https://{name}.share.invalid/"))
        .collect()
}

fn offer(seeds: Vec<String>, bandwidth: u64) -> CrawlOffer {
    CrawlOffer {
        seeds,
        site_hops: Some(1),
        bandwidth_kib_per_sec: bandwidth,
        max_index_pages: None,
    }
}

async fn post_offer(number: u16, offer: &CrawlOffer) -> CrawlShare {
    let response = client()
        .post(format!("{}/crawl/share", node(number).engine()))
        .json(offer)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    response.json().await.unwrap()
}

fn owned(share: &CrawlShare) -> BTreeSet<String> {
    share
        .seeds
        .iter()
        .filter_map(|seed| site_of(seed))
        .collect()
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn high_trust_nodes_split_shared_seeds_and_take_over_when_one_drops_out() {
    let names: Vec<String> = (0..30).map(|n| format!("s{n}")).collect();
    let shared: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut three_only = seeds(&shared);
    three_only.extend(seeds(&["only-three"]));
    let offers = [
        offer(seeds(&shared), 256),
        offer(seeds(&shared), 512),
        offer(three_only, 1024),
    ];
    let (k1, k2, k3) = (public_key(1), public_key(2), public_key(3));
    let pair = BTreeSet::from([k1.clone(), k2.clone()]);

    // All three offer; 1 and 2 split, 3 counts for no one but itself.
    let start = Instant::now();
    let shares = loop {
        let mut shares = Vec::new();
        for (number, offer) in (1..=3).zip(&offers) {
            shares.push(post_offer(number, offer).await);
        }
        let nodes = |share: &CrawlShare| share.nodes.iter().cloned().collect::<BTreeSet<_>>();
        if nodes(&shares[0]) == pair && nodes(&shares[1]) == pair {
            break shares;
        }
        assert!(
            start.elapsed() < SPLIT_TIMEOUT,
            "no split between nodes 1 and 2: {shares:#?}"
        );
        tokio::time::sleep(REPOST).await;
    };
    let (one, two) = (owned(&shares[0]), owned(&shares[1]));
    assert!(one.is_disjoint(&two), "a site went to both: {shares:#?}");
    assert_eq!(one.len() + two.len(), 30);
    assert!(!one.is_empty() && !two.is_empty(), "{shares:#?}");
    let elsewhere = |share: &CrawlShare| share.elsewhere.iter().cloned().collect::<BTreeSet<_>>();
    assert_eq!(elsewhere(&shares[0]), two);
    assert_eq!(elsewhere(&shares[1]), one);
    // Node 3 is low trust to both: its offer reaches neither, and it holds no other's.
    let only_three = "only-three.share.invalid".to_owned();
    for share in &shares[..2] {
        assert!(!share.nodes.contains(&k3) && !share.elsewhere.contains(&only_three));
    }
    assert_eq!(shares[2].nodes, [k3]);
    assert_eq!(owned(&shares[2]).len(), 31);

    // Node 2 stops offering: node 1 takes every shared site.
    let start = Instant::now();
    loop {
        let share = post_offer(1, &offers[0]).await;
        if share.nodes == [k1.clone()] {
            assert_eq!(owned(&share).len(), 30, "{share:#?}");
            assert!(share.elsewhere.is_empty(), "{share:#?}");
            break;
        }
        assert!(
            start.elapsed() < DROP_TIMEOUT,
            "node 2's sites stayed with it: {share:#?}"
        );
        tokio::time::sleep(REPOST).await;
    }
}
