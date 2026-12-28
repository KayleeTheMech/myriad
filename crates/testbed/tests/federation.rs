//! Federation between the three running nodes (D0105): which node finds pages only
//! another node holds, by trust level and switch, and merging. Run by `make feature-test` and
//! `make wikipedia-test`; gate 6 (Wikipedia) is in `wikipedia.rs`, which only the latter runs.
//!
//! Peers are `http://engine-N:29174` (compose). Node 1 trusts 2 high and 3 low, node 2 trusts 1 and
//! 3 high, node 3 trusts both low.

mod support;

use common::{PeerOutcome, SearchResponse};

use support::federation::{
    Found, LOW_TRUST, TRIES, all_finished, finds_remote, outcome, search_until_answered,
};
use support::{Host, Node, fetched_entries, node};

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn node_2_finds_pages_only_node_1_and_only_node_3_hold() {
    all_finished().await;
    let (found, responses) = finds_remote(node(2), node(1), &Host::mock("news-a.test"), &[]).await;
    assert_eq!(found, Found::Merged, "{responses:#?}");
    let (found, responses) = finds_remote(node(2), node(3), &Host::mock("slop-a.test"), &[]).await;
    assert_eq!(found, Found::Merged, "{responses:#?}");
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn node_1_finds_node_2s_pages_and_node_3s_only_with_low_trust() {
    all_finished().await;
    let (found, responses) = finds_remote(node(1), node(2), &Host::mock("news-b.test"), &[]).await;
    assert_eq!(found, Found::Merged, "{responses:#?}");

    let slop = Host::mock("slop-b.test");
    let (found, responses) = finds_remote(node(1), node(3), &slop, &[]).await;
    assert_eq!(found, Found::Not, "{responses:#?}");
    for response in &responses {
        assert_eq!(
            outcome(response, 3),
            Some(PeerOutcome::NotAsked),
            "{response:#?}"
        );
    }
    let (found, responses) = finds_remote(node(1), node(3), &slop, LOW_TRUST).await;
    assert_ne!(found, Found::Not, "{responses:#?}");
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn node_3_searches_alone_by_default_and_asks_both_with_low_trust() {
    all_finished().await;
    for (holder, host) in [(1, "mixed-a.test"), (2, "mixed-b.test")] {
        let host = Host::mock(host);
        let (found, responses) = finds_remote(node(3), node(holder), &host, &[]).await;
        assert_eq!(found, Found::Not, "{responses:#?}");
        for response in &responses {
            assert_eq!(
                outcome(response, 1),
                Some(PeerOutcome::NotAsked),
                "{response:#?}"
            );
            assert_eq!(
                outcome(response, 2),
                Some(PeerOutcome::NotAsked),
                "{response:#?}"
            );
        }
        let (found, responses) = finds_remote(node(3), node(holder), &host, LOW_TRUST).await;
        assert_ne!(found, Found::Not, "{responses:#?}");
    }
}

/// Gate 8: pages only a low-trust peer holds appear in the low-trust section when the merged 20
/// lack them. Node 1 asks node 3, which holds the slop hosts' pages alone.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn low_trust_only_pages_appear_in_the_low_trust_section() {
    all_finished().await;
    let mut sections = Vec::new();
    for host in ["slop-a.test", "slop-b.test"] {
        let (found, responses) = finds_remote(node(1), node(3), &Host::mock(host), LOW_TRUST).await;
        assert_ne!(found, Found::Not, "{responses:#?}");
        sections.push(found);
        for response in &responses {
            for result in &response.low_trust {
                assert!(
                    response.results.iter().all(|r| r.url != result.url),
                    "{} in both sections",
                    result.url
                );
            }
        }
    }
    eprintln!("low-trust pages found in: {sections:?}");
}

/// Ranks within which every node's own index must hold the page, so all three sources carry it:
/// a peer answers with its index's top 100 (`federation::MAX_RESULTS`), the same list its
/// `local_only` search merges from.
const CARRIED_WITHIN: usize = 10;

/// Whether `node`'s own index ranks `url` within [`CARRIED_WITHIN`] for `query`.
async fn carries(node: &Node, query: &str, url: &str) -> bool {
    let local: SearchResponse = node
        .search(query, &[("local_only", "true"), ("limit", "100")])
        .await;
    local
        .results
        .iter()
        .take(CARRIED_WITHIN)
        .any(|r| r.url == url)
}

/// Node 2 asks both peers at high trust. A page all three indexes rank near the top comes from
/// the local index and from both answers, so exactly one hit shows the three copies folded into
/// one. A merge that dropped remote hits altogether would pass here too; the node 2 test above
/// rules that out for the same searcher.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_blog_page_all_three_nodes_hold_appears_once() {
    all_finished().await;
    let blog = Host::mock("blog.test");
    let mut candidates = fetched_entries(node(1), &blog).await;
    for other in [node(2), node(3)] {
        let fetched = fetched_entries(other, &blog).await;
        candidates.retain(|e| fetched.iter().any(|f| f.url == e.url));
    }
    let mut checked = 0;
    for entry in candidates.iter().take(3 * TRIES) {
        if checked == TRIES {
            break;
        }
        let mut carried = true;
        for holder in [node(1), node(2), node(3)] {
            carried &= carries(holder, &entry.title, &entry.url).await;
        }
        if !carried {
            continue;
        }
        let response =
            search_until_answered(node(2), &[1, 3], &entry.title, &[("limit", "100")]).await;
        if outcome(&response, 1) != Some(PeerOutcome::Answered)
            || outcome(&response, 3) != Some(PeerOutcome::Answered)
        {
            continue;
        }
        let hits = response
            .results
            .iter()
            .filter(|r| r.url == entry.url)
            .count();
        assert_eq!(hits, 1, "{response:#?}");
        checked += 1;
    }
    assert!(
        checked > 0,
        "no blog page that all three indexes rank within {CARRIED_WITHIN}, with both peers answering"
    );
}
