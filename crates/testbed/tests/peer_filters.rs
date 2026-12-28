//! A search's filters at the peers (D0062, PQ34) on the running nodes. Run only by the
//! peer-filters phase of `make feature-test`, which recreates engine-3 with engine-2 pinned
//! `high`: a node fetches a filter a peer's search names only for a peer it trusts high (plan question 3),
//! and in compose's table engine-3 holds both peers `low`. engine-2 holds engine-1 and engine-3
//! `high`; engine-1 holds filters-1's `trans-friendly` as a label and `useful` as favor; engine-3
//! holds `slop` and so knows filters-1's key at `http://filters-1:29175`, where it fetches from.
//!
//! Observed: a search on node 2 favoring `trans-friendly` and `useful`:
//! engine-1 applies both; engine-3 starts fetching the first and skips the second for its fetch
//! limit (one new filter per 20 s), applies the first once fetched; a copy older than the poll
//! interval is refreshed under the same limit, so the second waits again until a search names
//! it alone, then both are applied once the index has them. A search on node 1 with low-trust
//! results sends engine-3 (low to node 1) no filters and engine-2 (high) its own. Node 1's `/peers` keeps counts only.

mod support;

use std::time::{Duration, Instant};

use serde_json::Value;

use common::{FiltersSummary, PeerReport, SearchResponse, SkipReason};

use support::hostile::token;
use support::users::compose;
use support::{client, json, node};

/// The engine's limit of one new filter fetch per 20 s, plus the index's filter poll (5 s in
/// compose) and a margin.
const NEXT_FETCH: Duration = Duration::from_secs(27);

/// Fails unless engine-3 runs with engine-2 pinned high: under compose's own table it fetches
/// nothing for engine-2, and the test would prove nothing.
fn require_engine_3_trusting_engine_2() {
    let config = compose(&["exec", "-T", "engine-3", "engine", "config"]);
    assert!(
        config.contains("http://engine-2:29174 high"),
        "engine-3 does not hold engine-2 high; run `make feature-test` (its peer-filters phase \
         recreates engine-3 with that peer entry):\n{config}"
    );
}

fn peer<'a>(response: &'a SearchResponse, url: &str) -> &'a PeerReport {
    let found = response.peers.iter().find(|p| p.url == url);
    found.unwrap_or_else(|| panic!("no report for {url}: {:?}", response.peers))
}

fn counts(applied: usize, skipped: &[(SkipReason, usize)]) -> Option<FiltersSummary> {
    Some(FiltersSummary {
        sent: 2,
        applied: Some(applied),
        skipped: skipped.iter().copied().collect(),
    })
}

/// A search on node 2 with a fresh token, choosing the two filters.
async fn chosen_search() -> SearchResponse {
    // Both unheld at engine-3: `transphobic` may be there already (hosted.rs subscribes a user
    // of node 3 to it), and a held filter is applied, never fetched or rate limited.
    let switches = [("favor", "trans-friendly,useful")];
    node(2).search(&token("peerfilters"), &switches).await
}

#[tokio::test]
#[ignore = "needs the running compose nodes with engine-3 trusting engine-2; make feature-test"]
async fn the_search_filters_reach_high_trust_peers_which_apply_or_fetch_them() {
    require_engine_3_trusting_engine_2();
    let (one, three) = ("http://engine-1:29174", "http://engine-3:29174");

    let first = chosen_search().await;
    assert_eq!(
        peer(&first, one).filters,
        counts(2, &[]),
        "engine-1 holds both"
    );
    assert_eq!(
        peer(&first, three).filters,
        counts(0, &[(SkipReason::RateLimit, 1), (SkipReason::Fetching, 1)]),
        "engine-3 fetches the first and waits for its limit for the second"
    );

    // The first is applied; being older than the poll interval (5 s in compose) its refresh
    // takes the token that is back, ahead of the second.
    tokio::time::sleep(NEXT_FETCH).await;
    let second = chosen_search().await;
    assert_eq!(
        peer(&second, three).filters,
        counts(1, &[(SkipReason::RateLimit, 1)]),
        "the first applied and refreshed, the second still waiting for a token"
    );

    // Naming only the second leaves the token to it.
    tokio::time::sleep(NEXT_FETCH).await;
    let started = node(2)
        .search(&token("peerfilters"), &[("favor", "useful")])
        .await;
    assert_eq!(
        peer(&started, three).filters,
        Some(FiltersSummary {
            sent: 1,
            applied: Some(0),
            skipped: [(SkipReason::Fetching, 1)].into(),
        }),
        "the second is being fetched now"
    );

    let start = Instant::now();
    loop {
        let later = chosen_search().await;
        if peer(&later, three).filters == counts(2, &[]) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "engine-3 did not apply both: {:?}",
            peer(&later, three).filters
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
    }

    // Node 1 holds engine-3 low: asked with low-trust results on, it is sent no filters.
    let low = node(1)
        .search(&token("peerfilters"), &[("low_trust", "on")])
        .await;
    assert_eq!(peer(&low, three).filters, None, "{:?}", low.peers);
    let to_two = peer(&low, "http://engine-2:29174").filters.clone();
    assert!(
        to_two.as_ref().is_some_and(|s| s.applied.is_some()),
        "engine-2 is high to node 1 and reports: {to_two:?}"
    );

    // Node 1's `/peers` keeps the last report per peer in counts, with no filter's name.
    let states: Value = json(client().get(format!("{}/peers", node(1).engine()))).await;
    let two = states
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["url"] == "http://engine-2:29174")
        .unwrap();
    let last = two["last_filters"]
        .as_object()
        .expect("last_filters for engine-2");
    for (field, value) in last {
        assert!(
            ["sent", "applied", "skipped"].contains(&field.as_str()),
            "{field}"
        );
        let text = value.to_string();
        assert!(
            !text.contains("trans"),
            "a filter's name in {field}: {text}"
        );
    }
}
