//! Federation helpers of `federation.rs`, `crawl.rs` and the Wikipedia federation test.
//!
//! Peers are `http://engine-N:29174` (compose). Node 1 trusts 2 high and 3 low, node 2 trusts 1 and
//! 3 high, node 3 trusts both low.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use common::{PeerOutcome, SearchResponse};
use testbed::mock_sites::ManifestEntry;

use super::{Host, NODES, Node, fetched_entries};

/// Pages tried per check.
pub const TRIES: usize = 10;
/// Retries of one query whose peer did not answer, e.g. after a 429 from its rate limit.
const RETRIES: usize = 5;
pub const LOW_TRUST: &[(&str, &str)] = &[("low_trust", "true")];

pub fn peer_url(number: u16) -> String {
    format!("http://engine-{number}:29174")
}

pub fn outcome(response: &SearchResponse, number: u16) -> Option<PeerOutcome> {
    response
        .peers
        .iter()
        .find(|p| p.url == peer_url(number))
        .map(|p| p.outcome)
}

pub async fn all_finished() {
    for node in &NODES {
        node.finished_status().await;
    }
}

/// Pages of `host` that `holder` fetched and the two other nodes did not, each its holder's first
/// result for its own title. With equal weights, scores tie rank by rank and ties go to local
/// results and earlier peers, so a peer's page lower than about 5th never reaches the merged top
/// 20; slop pages often outrank a title's own page.
pub async fn held_only_by(holder: &Node, host: &Host) -> Vec<ManifestEntry> {
    let mut only = Vec::new();
    for entry in fetched_entries(holder, host).await {
        if only.len() == TRIES {
            break;
        }
        let local = holder.search(&entry.title, &[("local_only", "true")]).await;
        if local.results.first().map(|r| &r.url) != Some(&entry.url) {
            continue;
        }
        let mut elsewhere = false;
        for other in NODES.iter().filter(|n| n.number != holder.number) {
            let local = other.search(&entry.title, &[("local_only", "true")]).await;
            elsewhere |= local.results.iter().any(|r| r.url == entry.url);
        }
        if !elsewhere {
            only.push(entry);
        }
    }
    assert!(
        !only.is_empty(),
        "node {}: no page of {} held only by it",
        holder.number,
        host.name
    );
    only
}

/// When the last federated search of this helper started.
static LAST_SEARCH: Mutex<Option<Instant>> = Mutex::new(None);

/// Waits until a second has passed since the last call, so a loop of searches stays within the
/// engine's per-peer search pacing (`MYRIAD_PEER_SEARCH_RATE`, 1 per second) and its refill.
async fn pace() {
    let wait = {
        let mut last = LAST_SEARCH.lock().unwrap();
        let now = Instant::now();
        let at = last.map_or(now, |l| (l + Duration::from_secs(1)).max(now));
        *last = Some(at);
        at - now
    };
    tokio::time::sleep(wait).await;
}

/// Searches `node` until each of `peers` has an answer or a final outcome; returns the last
/// response. Calls are spaced one second apart.
pub async fn search_until_answered(
    node: &Node,
    peers: &[u16],
    query: &str,
    switches: &[(&str, &str)],
) -> SearchResponse {
    pace().await;
    let mut response = node.search(query, switches).await;
    for _ in 0..RETRIES {
        let outcomes: Vec<Option<PeerOutcome>> =
            peers.iter().map(|&peer| outcome(&response, peer)).collect();
        let wait = if outcomes.contains(&Some(PeerOutcome::BackingOff)) {
            // The first backoff after a timeout is 30 s (D0041).
            Duration::from_secs(31)
        } else if outcomes
            .iter()
            .any(|o| matches!(o, Some(PeerOutcome::Error | PeerOutcome::Timeout)))
        {
            // 429 from the peer's rate limit, or a slow answer under crawl load.
            Duration::from_secs(2)
        } else {
            break;
        };
        tokio::time::sleep(wait).await;
        response = node.search(query, switches).await;
    }
    response
}

/// Where a remote page showed up in the default 20 (D0105).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    Merged,
    /// The section of pages only low-trust peers returned (choice 14).
    LowTrust,
    Not,
}

/// Where `searcher` shows one of the pages of `host` that only `holder` holds, with the default
/// limit: in the merged 20, else in the low-trust section.
pub async fn finds_remote(
    searcher: &Node,
    holder: &Node,
    host: &Host,
    switches: &[(&str, &str)],
) -> (Found, Vec<SearchResponse>) {
    let mut responses = Vec::new();
    let mut best = Found::Not;
    for entry in held_only_by(holder, host).await {
        let response =
            search_until_answered(searcher, &[holder.number], &entry.title, switches).await;
        if response.results.iter().any(|r| r.url == entry.url) {
            responses.push(response);
            return (Found::Merged, responses);
        }
        if response.low_trust.iter().any(|r| r.url == entry.url) {
            best = Found::LowTrust;
        }
        responses.push(response);
    }
    (best, responses)
}
