//! Crawl of the testbed by the three running nodes (D0104, per node by D0011
//! gate 5). The nodes crawl on start; `make feature-test` covers the generated hosts and
//! `intranet.test`, `make wikipedia-test` (`MYRIAD_CRAWL_WIKIPEDIA=1`) adds each node's Wikipedia
//! host.
//!
//! Only requests with the crawler's user agent from the node's crawler address count as that
//! node's crawl: the readiness check, other tests and the other crawlers also request pages.

mod support;

use std::collections::HashSet;

use serde_json::Value;

use common::{PeerOutcome, SearchResponse};
use testbed::generate::{INTRANET_HOST, INTRANET_WORD};

use support::federation::{LOW_TRUST, outcome, search_until_answered};
use support::{Host, NODES, fetched_entries, json, node, path_of, search};

/// `MYRIAD_MAX_DEPTH` in compose.
const MAX_DEPTH: u32 = 10;
const INTRANET_PAGES: usize = 100;

/// `MYRIAD_MAX_PAGES_PER_HOST` of the crawlers: the Makefile's `MAX_PAGES`, exported as
/// `MYRIAD_MAX_PAGES`.
fn max_fetches() -> u32 {
    std::env::var("MYRIAD_MAX_PAGES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(200)
}
/// Fetched manifest pages tried per host for the search check.
const SEARCH_TRIES: usize = 30;

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn public_and_private_crawls_of_every_node_finish_within_ten_minutes() {
    for node in &NODES {
        node.finished_status().await;
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn every_host_has_between_half_and_all_of_max_pages_fetches_and_half_ingested() {
    let max = max_fetches();
    let min = max / 2;
    for node in &NODES {
        let status = node.finished_status().await;
        let mut scoped: Vec<_> = node
            .public_hosts()
            .into_iter()
            .map(|host| (host.name, &status.public))
            .collect();
        if node.private {
            scoped.push((INTRANET_HOST.to_owned(), &status.private));
        }
        for (name, scope) in scoped {
            let counts = scope
                .hosts
                .get(&name)
                .unwrap_or_else(|| panic!("node {}: {name} missing from {scope:?}", node.number));
            assert!(
                (min..=max).contains(&counts.fetched),
                "node {}: {name}: {counts:?}",
                node.number
            );
            assert!(
                counts.ingested >= min,
                "node {}: {name}: {counts:?}",
                node.number
            );
        }
    }
}

/// `/trap/{depth}/{branch}` with a depth below the crawl depth limit.
fn is_shallow_trap(path: &str) -> bool {
    path.strip_prefix("/trap/")
        .and_then(|rest| rest.split('/').next())
        .and_then(|depth| depth.parse::<u32>().ok())
        .is_some_and(|depth| depth < MAX_DEPTH)
}

/// Entry pages outside the manifest: the root, and the Wikipedia hosts' article listings.
fn is_entry_page(path: &str) -> bool {
    path == "/"
        || path
            .strip_prefix("/articles/")
            .is_some_and(|n| n.parse::<u32>().is_ok())
}

/// The node's own hosts, `intranet.test` for node 1.
fn own_hosts(node: &support::Node) -> Vec<Host> {
    let mut hosts = node.public_hosts();
    if node.private {
        hosts.push(Host::intranet());
    }
    hosts
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn every_page_request_is_a_manifest_url_or_a_shallow_trap_page() {
    for node in &NODES {
        node.finished_status().await;
        for host in own_hosts(node) {
            let manifest: HashSet<String> = host
                .manifest()
                .await
                .iter()
                .map(|e| path_of(&e.url))
                .collect();
            for path in node.crawler_paths(&host).await {
                assert!(
                    path == "/robots.txt"
                        || manifest.contains(&path)
                        || is_shallow_trap(&path)
                        || is_entry_page(&path),
                    "node {}: {}: unexpected request {path}",
                    node.number,
                    host.name
                );
            }
        }
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn robots_txt_is_requested_from_each_host_before_its_first_page() {
    for node in &NODES {
        node.finished_status().await;
        for host in own_hosts(node) {
            let paths = node.crawler_paths(&host).await;
            let robots = paths.iter().position(|p| p == "/robots.txt");
            let first_page = paths.iter().position(|p| p != "/robots.txt");
            assert!(
                robots.is_some() && robots < first_page,
                "node {}: {}: {:?}",
                node.number,
                host.name,
                &paths[..paths.len().min(5)]
            );
        }
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn no_request_carries_a_mozilla_user_agent() {
    for node in &NODES {
        node.finished_status().await;
        for host in own_hosts(node) {
            for request in host.requests().await {
                assert!(
                    !request["user_agent"]
                        .as_str()
                        .is_some_and(|ua| ua.starts_with("Mozilla/")),
                    "{}: {request}",
                    host.name
                );
            }
        }
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_fetched_page_is_found_by_its_title_through_the_engine() {
    for node in &NODES {
        node.finished_status().await;
        for host in node.public_hosts() {
            let candidates: Vec<_> = fetched_entries(node, &host)
                .await
                .into_iter()
                .take(SEARCH_TRIES)
                .collect();
            assert!(
                !candidates.is_empty(),
                "node {}: {}: no fetched page",
                node.number,
                host.name
            );
            let mut found = false;
            for entry in &candidates {
                // Local only: this checks the node's own crawl, and keeps the peers' rate limits free.
                let response = node.search(&entry.title, &[("local_only", "true")]).await;
                if response.results.iter().any(|r| r.url == entry.url) {
                    found = true;
                    break;
                }
            }
            assert!(
                found,
                "node {}: {}: none of {} fetched pages found by title",
                node.number,
                host.name,
                candidates.len()
            );
        }
    }
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn private_crawl_ingests_every_intranet_page() {
    let node = node(1);
    let status = node.finished_status().await;
    let intranet = Host::intranet();
    let manifest = intranet.manifest().await;
    assert_eq!(manifest.len(), INTRANET_PAGES);
    let fetched: HashSet<String> = node.crawler_paths(&intranet).await.into_iter().collect();
    for entry in &manifest {
        assert!(
            fetched.contains(&path_of(&entry.url)),
            "{} not fetched",
            entry.url
        );
    }
    let counts = status.private.hosts[INTRANET_HOST];
    assert!(counts.ingested as usize >= INTRANET_PAGES, "{counts:?}");
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn neither_crawl_follows_a_link_into_the_other_scope() {
    node(1).finished_status().await;
    let all_paths = |records: Vec<Value>| -> Vec<String> {
        records
            .into_iter()
            .map(|r| r["path"].as_str().unwrap().to_owned())
            .collect()
    };
    let intranet_paths = all_paths(Host::intranet().requests().await);
    assert!(!intranet_paths.iter().any(|p| p == "/from-public"));
    let blog_paths = all_paths(Host::mock("blog.test").requests().await);
    assert!(!blog_paths.iter().any(|p| p == "/only-from-intranet"));
}

/// D0105: no node's search returns the intranet word, federated or not.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn intranet_word_is_found_only_through_node_1s_private_index() {
    for node in &NODES {
        node.finished_status().await;
    }
    let private: SearchResponse =
        json(search(&node(1).index(), "/private/search", INTRANET_WORD)).await;
    assert!(!private.results.is_empty());
    assert!(
        private
            .results
            .iter()
            .all(|r| r.url.starts_with(&format!("http://{INTRANET_HOST}:"))),
        "{private:?}"
    );
    for node in &NODES {
        let peers: Vec<u16> = NODES
            .iter()
            .map(|n| n.number)
            .filter(|&n| n != node.number)
            .collect();
        for switches in [&[][..], LOW_TRUST] {
            let public = search_until_answered(node, &peers, INTRANET_WORD, switches).await;
            assert!(
                public.results.is_empty() && public.low_trust.is_empty(),
                "node {} {switches:?}: {public:?}",
                node.number
            );
            // With low trust on, every node asks both peers; an unanswered peer would leave its
            // public index unchecked for the word.
            if switches == LOW_TRUST {
                for &peer in &peers {
                    assert_eq!(
                        outcome(&public, peer),
                        Some(PeerOutcome::Answered),
                        "node {} peer {peer}: {public:?}",
                        node.number
                    );
                }
            }
        }
    }
}
