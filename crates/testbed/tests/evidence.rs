//! Crawled-id evidence through the federation (D0055, `docs/protocol.md`): engine-1's
//! `POST /evidence`, which the filters service of a hosted or live node asks before each release,
//! answers from its own index and from node 2, its one high-trust peer, which it asks on
//! `POST /federation/known`. On the compose nodes: `make up`, then
//! `cargo test -p testbed --test evidence -- --ignored`.

mod support;

use std::collections::BTreeSet;

use common::{Evidence, signing};

use support::taggers::node_key;
use support::{Host, Node, client, fetched_entries, json, node};

/// The ids of `ids` that `holder`'s index holds, by its `POST /pages/known`.
async fn held_by(holder: &Node, ids: &[String]) -> BTreeSet<String> {
    let request = client()
        .post(format!("{}/pages/known", holder.index()))
        .json(ids);
    json::<Vec<String>>(request).await.into_iter().collect()
}

/// engine-1's `POST /evidence` for `ids`, leaving out the peers whose keys are in `exclude`.
async fn evidence(ids: &[String], exclude: &[String]) -> Evidence {
    let request = client()
        .post(format!("{}/evidence", node(1).engine()))
        .json(&serde_json::json!({ "ids": ids, "exclude": exclude }));
    json(request).await
}

#[tokio::test]
#[ignore = "needs the compose nodes (make up)"]
async fn evidence_counts_node_2s_pages_through_federation_known_unless_node_2_voted() {
    node(1).finished_status().await;
    node(2).finished_status().await;
    // news-b.test is a seed of node 2 only; node 1 may still reach some of its pages by links.
    let host = Host::mock("news-b.test");
    let fetched: Vec<String> = fetched_entries(node(2), &host)
        .await
        .into_iter()
        .map(|entry| entry.canonical_id)
        .collect();
    let by_2 = held_by(node(2), &fetched).await;
    assert!(
        !by_2.is_empty(),
        "node 2's index holds no page of {fetched:?}"
    );
    let asked: Vec<String> = by_2.iter().cloned().collect();
    let by_1 = held_by(node(1), &asked).await;
    let made_up = "made-up.invalid/evidence".to_owned();
    let mut ids = asked.clone();
    ids.push(made_up.clone());
    let node_2 = signing::encode_key(&node_key(2).verifying_key());

    // No issuer to leave out: node 2 answers for every page it holds, signed for this request.
    let answer = evidence(&ids, &[]).await;
    assert_eq!(answer.known.iter().cloned().collect::<BTreeSet<_>>(), by_2);
    for id in &by_2 {
        let holders = &answer.by[id];
        assert!(holders.contains(&node_2), "{id}: {holders:?}");
        assert_eq!(holders.contains(&"self".to_owned()), by_1.contains(id));
    }
    assert!(!answer.by.contains_key(&made_up), "{answer:?}");

    // Node 2 among a tally's issuers: only this node's own index counts.
    let answer = evidence(&ids, std::slice::from_ref(&node_2)).await;
    assert_eq!(answer.known.iter().cloned().collect::<BTreeSet<_>>(), by_1);
    for (id, holders) in &answer.by {
        assert_eq!(holders, &["self"], "{id}");
    }
}
