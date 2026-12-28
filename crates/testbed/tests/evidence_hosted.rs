//! The hosted node's evidence checks in containers (D0055, `compose/hosting.yml`):
//! filters-1 asks engine-1's `POST /evidence` before a page verdict and crawler-1's `/verify`
//! before a domain cull. Run only by `make evidence-hosted-test`, which starts the three nodes
//! from empty volumes and recreates filters-1 with the overlay's two evidence variables (the
//! overlay itself needs Caddy and TLS) and `MYRIAD_CULL_MIN_PAGES=3`, so a domain of a few pages
//! can be culled.
//!
//! Observed: a page node 1's index holds gets a verdict from voters certified by node 2 (this
//! node's own index counts); a page only node 2 holds gets one from voters certified by node 1
//! but not from voters certified by node 2 (the issuer is left out); a page nobody holds gets none
//! from three voters; a domain of three fetched pages voted slop is culled, which with the crawler
//! URL set needs the sample fetch through crawler-1 to confirm it.
//! Not observed: a sample fetch that fails (every voted page of a domain exists here), and
//! Caddy's TLS in front of filters-1.

mod support;

use std::collections::BTreeSet;

use common::{Tag, TagDirection, signing};

use support::taggers::{
    AGED, Tagger, domain_id, entries, eventually, node_key, page_id, release, review, send_paced,
};
use support::users::compose;
use support::{Host, Node, client, fetched_entries, json, node};

const VERDICT_FILTER: &str = "useful";
const CULL_HOST: &str = "news-a.test";

/// Fails unless filters-1 runs with the phase's settings: a plain `cargo test --ignored` would run
/// with both checks off and prove nothing.
fn require_evidence_checks() {
    let config = compose(&["exec", "-T", "filters-1", "filters", "config"]);
    for (key, value) in [
        ("evidence_engine_url", "http://engine-1:29173"),
        ("evidence_crawler_url", "http://crawler-1:29172"),
        ("cull_min_pages", "3"),
    ] {
        let set = config
            .lines()
            .any(|line| line.trim_start().starts_with(key) && line.contains(value));
        assert!(
            set,
            "filters-1 lacks {key} {value}; run `make evidence-hosted-test` (it recreates filters-1 \
             with the hosted overlay's evidence variables):\n{config}"
        );
    }
}

/// The ids of `ids` that `holder`'s index holds, by its `POST /pages/known`.
async fn held_by(holder: &Node, ids: &[String]) -> BTreeSet<String> {
    let request = client()
        .post(format!("{}/pages/known", holder.index()))
        .json(ids);
    json::<Vec<String>>(request).await.into_iter().collect()
}

/// Each of `taggers` voting that every page of `urls` belongs in `filter`.
fn votes(taggers: &[Tagger], urls: &[String], filter: &str) -> Vec<Tag> {
    taggers
        .iter()
        .flat_map(|tagger| {
            urls.iter()
                .map(|url| tagger.tag(&page_id(url), filter, TagDirection::Belongs))
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs filters-1 with the hosted evidence variables: make evidence-hosted-test"]
async fn verdicts_need_a_held_page_and_a_cull_needs_the_crawlers_sample() {
    require_evidence_checks();
    node(1).finished_status().await;
    node(2).finished_status().await;

    // A page node 1 holds, two that only node 2 holds (news-b.test is node 2's seed alone; node 1
    // may reach some of its pages by links, so those are left out) and one nobody holds.
    let own = fetched_entries(node(1), &Host::mock("blog.test")).await;
    let own_url = own
        .first()
        .expect("node 1 fetched no page of blog.test")
        .url
        .clone();
    let theirs = fetched_entries(node(2), &Host::mock("news-b.test")).await;
    let urls_2: Vec<String> = theirs.iter().map(|entry| entry.url.clone()).collect();
    let ids_2: Vec<String> = theirs
        .iter()
        .map(|entry| entry.canonical_id.clone())
        .collect();
    let held_1 = held_by(node(1), &ids_2).await;
    let only_2: Vec<String> = theirs
        .iter()
        .filter(|entry| !held_1.contains(&entry.canonical_id))
        .map(|entry| entry.url.clone())
        .collect();
    assert!(
        only_2.len() >= 2,
        "fewer than two pages of news-b.test are held by node 2 alone ({} of {}): {urls_2:?}",
        only_2.len(),
        urls_2.len()
    );
    let (by_1_voters, by_2_voters) = (&only_2[0], &only_2[1]);
    let nobody = format!(
        "http://blog.test:29900/hosted-evidence-{}",
        signing::nonce().to_ascii_lowercase()
    );

    let from_1 = Tagger::many(3, &node_key(1), AGED);
    let from_2 = Tagger::many(3, &node_key(2), AGED);
    // The domain to cull: node 1's pages of one host, voted slop.
    let culled = fetched_entries(node(1), &Host::mock(CULL_HOST)).await;
    assert!(
        culled.len() >= 3,
        "node 1 fetched {} pages of {CULL_HOST}",
        culled.len()
    );
    let cull_urls: Vec<String> = culled
        .iter()
        .take(4)
        .map(|entry| entry.url.clone())
        .collect();

    let mut tags = votes(&from_2, std::slice::from_ref(&own_url), VERDICT_FILTER);
    tags.extend(votes(
        &from_1,
        std::slice::from_ref(by_1_voters),
        VERDICT_FILTER,
    ));
    tags.extend(votes(
        &from_2,
        std::slice::from_ref(by_2_voters),
        VERDICT_FILTER,
    ));
    tags.extend(votes(
        &from_1,
        std::slice::from_ref(&nobody),
        VERDICT_FILTER,
    ));
    tags.extend(votes(&from_1, &cull_urls, "slop"));
    let total = tags.len();
    let sent = send_paced(tags).await;
    assert_eq!(sent.accepted, total, "filters-1 refused votes: {sent:?}");

    let (held, by_node_2, by_node_2_issuer) = (
        page_id(&own_url),
        page_id(by_1_voters),
        page_id(by_2_voters),
    );
    let verdicts = eventually(|| {
        let ids = [held.clone(), by_node_2.clone()];
        async move {
            release().await;
            let listed = entries(VERDICT_FILTER).await;
            ids.iter()
                .all(|id| listed.get(id).map(String::as_str) == Some("verdict"))
        }
    })
    .await;
    let listed = entries(VERDICT_FILTER).await;
    assert!(
        verdicts,
        "no verdict for the page node 1 holds ({held}) or the page node 2 holds for node 1's voters \
         ({by_node_2}): {listed:?}"
    );
    // The same release ran the evidence round, so a page without a verdict was refused for want of it.
    assert!(
        !listed.contains_key(&by_node_2_issuer),
        "verdict for {by_node_2_issuer}, which only node 2 holds, from node 2's own voters"
    );
    assert!(
        !listed.contains_key(&page_id(&nobody)),
        "verdict for a page no index holds"
    );

    let domain = domain_id(CULL_HOST);
    let cull = eventually(|| {
        let domain = domain.clone();
        async move {
            release().await;
            entries("slop").await.get(&domain).map(String::as_str) == Some("cull")
        }
    })
    .await;
    let unconfirmed: Vec<_> = review()
        .await
        .into_iter()
        .filter(|(_, id, reason)| id == &domain && reason == "cull_unconfirmed")
        .collect();
    assert!(
        cull,
        "{domain} not culled after the sample fetch; review: {unconfirmed:?}; slop: {:?}",
        entries("slop").await
    );
}
