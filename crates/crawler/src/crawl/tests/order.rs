//! The order of the waiting links: nearest to a seed first, hosts taking turns.

use common::bloom;
use common::releases::LABEL_TIER_MAX_BYTES;
use common::{ReleaseManifest, Tier};

use super::*;

fn frontier(max_queued: usize) -> Frontier {
    let config = Config {
        max_queued_links: NonZeroUsize::new(max_queued).unwrap(),
        max_site_hops: Some(2),
        ..test_config()
    };
    Frontier::new(&config, 1)
}

fn push(frontier: &mut Frontier, link: &str, depth: u32, hops: u32) {
    let link = url(link);
    let domain = link.host_str().unwrap().to_owned();
    frontier.push_hopped(link, depth, &domain, hops);
}

fn drain(frontier: &mut Frontier) -> Vec<String> {
    std::iter::from_fn(|| frontier.next(|_| false))
        .map(|(url, ..)| url.to_string())
        .collect()
}

#[test]
fn fewer_domain_hops_go_first_then_fewer_link_hops() {
    let mut frontier = frontier(100);
    push(&mut frontier, "http://far.test/", 1, 1);
    push(&mut frontier, "http://deep.test/", 3, 0);
    push(&mut frontier, "http://near.test/", 1, 0);
    assert_eq!(
        drain(&mut frontier),
        ["http://near.test/", "http://deep.test/", "http://far.test/"]
    );
}

#[test]
fn hosts_of_one_distance_take_turns() {
    let mut frontier = frontier(100);
    for link in ["a.test/1", "a.test/2", "a.test/3", "b.test/1", "c.test/1"] {
        push(&mut frontier, &format!("http://{link}"), 1, 0);
    }
    push(&mut frontier, "http://b.test/2", 1, 0);
    let saved: Vec<String> = frontier.links().map(|(url, _)| url.to_string()).collect();
    let order = drain(&mut frontier);
    assert_eq!(
        order,
        [
            "a.test/1", "b.test/1", "c.test/1", "a.test/2", "b.test/2", "a.test/3"
        ]
        .map(|link| format!("http://{link}"))
    );
    assert_eq!(saved, order, "a saved frontier keeps the order");
}

#[test]
fn a_useful_domain_goes_first_among_links_of_one_distance() {
    let manifest = ReleaseManifest {
        filter: "useful".into(),
        tier: Tier::Label,
        version: 1,
        expires_at: u64::MAX,
        n: 100,
        fp_one_in: 1_000_000,
        // Fixed, so that the filter never holds by chance what it was not given.
        seed: "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc".to_owned(),
        bloom_sha256: String::new(),
        levels: Vec::new(),
    };
    let useful = bloom::build(manifest, ["domain:good.test"], LABEL_TIER_MAX_BYTES).unwrap();
    let mut frontier = frontier(100);
    frontier.useful = Some(Arc::new(useful));
    push(&mut frontier, "http://plain.test/", 1, 0);
    push(&mut frontier, "http://www.good.test/deep", 2, 0);
    push(&mut frontier, "http://www.good.test/", 1, 0);
    assert_eq!(
        drain(&mut frontier),
        [
            "http://www.good.test/",
            "http://plain.test/",
            "http://www.good.test/deep"
        ]
    );
}

#[test]
fn a_nearer_link_replaces_a_farther_one_in_a_full_frontier() {
    let mut frontier = frontier(2);
    push(&mut frontier, "http://far.test/1", 1, 1);
    push(&mut frontier, "http://far.test/2", 2, 1);
    push(&mut frontier, "http://near.test/", 1, 0);
    // No farther link is left to give way to this one.
    push(&mut frontier, "http://far.test/3", 2, 1);
    assert_eq!(frontier.dropped_full, 2);
    assert_eq!(frontier.queue.len(), 2);
    assert_eq!(
        drain(&mut frontier),
        ["http://near.test/", "http://far.test/1"]
    );
    // The replaced link can be queued again.
    push(&mut frontier, "http://far.test/2", 2, 1);
    assert_eq!(drain(&mut frontier), ["http://far.test/2"]);
}
