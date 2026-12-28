use serde_json::{Value, json};

use common::TagDirection::Belongs;

use super::*;
use crate::testutil::{Service, fellow, node, public, taggers, votes};

#[test]
fn capacity_has_headroom_and_respects_the_tier_caps() {
    use common::Tier::{Block, Label};
    assert_eq!(capacity(0, 0, Block, 2_000_000), Some(1_000));
    assert_eq!(capacity(8_000, 26_000, Block, 2_000_000), Some(10_000));
    // At the label cap the headroom shrinks, then the filter no longer fits.
    let most = capacity(550_000, 0, Label, 2_000_000).unwrap();
    assert!((550_000..687_500).contains(&most), "{most}");
    assert_eq!(capacity(600_000, 0, Label, 2_000_000), None);
    // The block cap holds all levels: about 11.1 million entries at one in 10³ for level 1,
    // less the room kept for the deeper levels.
    let most = capacity(9_000_000, 0, Block, 0).unwrap();
    assert!((9_000_000..11_250_000).contains(&most), "{most}");
    assert_eq!(capacity(11_200_000, 0, Block, 0), None);
    // Known ids take room from level 1: a million of them cost it about 2,000 entries.
    let with_known = capacity(11_000_000, 1_000_000, Block, 0).unwrap();
    let without = capacity(11_000_000, 0, Block, 0).unwrap();
    assert!(with_known < without, "{with_known} {without}");
    assert!(without - with_known < 5_000, "{with_known} {without}");
}

#[tokio::test]
async fn a_block_release_knows_the_ids_the_store_holds_that_are_not_its_entries() {
    use common::TagDirection::DoesNotBelong;
    let service = Service::start(&[]).await;
    let mut group = taggers(&service, &node(1), 2);
    group.extend(taggers(&service, &node(2), 1));
    let mut tags = votes(&service, &group, "page:bad.test/1", "slop", Belongs);
    tags.extend(votes(
        &service,
        &group,
        "page:good.test/1",
        "useful",
        Belongs,
    ));
    tags.extend(votes(
        &service,
        &group,
        "page:gone.test/2",
        "slop",
        DoesNotBelong,
    ));
    // One vote is no verdict: the tally stays pending and is not known.
    tags.extend(votes(
        &service,
        &group[..1],
        "page:waiting.test/3",
        "slop",
        Belongs,
    ));
    service.send_all(tags).await;
    service.release().await;

    let entries = service.entries("slop").await;
    assert!(entries.contains_key("page:bad.test/1"));
    let known = {
        let state = service.filters.state.lock().unwrap();
        let members = rules::entries(&state, "slop", &Default::default()).unwrap();
        rules::known_unlisted(&state, &members)
    };
    for id in [
        "page:good.test/1",
        "domain:good.test",
        "page:gone.test/2",
        "domain:gone.test",
        // An entry's domain is not an entry.
        "domain:bad.test",
    ] {
        assert!(known.contains(id), "{id}");
    }
    for id in [
        "page:bad.test/1",
        "page:waiting.test/3",
        "domain:waiting.test",
    ] {
        assert!(!known.contains(id), "{id}");
    }
    // The release holds the entry and no known id.
    let slop = service.fetch("slop").await;
    assert!(slop.bloom.contains("page:bad.test/1"));
    assert!(known.iter().all(|id| !slop.bloom.contains(id)));
}

#[tokio::test]
async fn kept_releases_are_served_after_a_restart_and_versions_keep_rising() {
    let service = Service::start(&[]).await;
    service.release().await;
    let first = service.fetch("slop").await;
    let restarted = service.restart(&[]).await;
    assert_eq!(restarted.fetch("slop").await, first);
    restarted.release().await;
    assert!(restarted.fetch("slop").await.version() > first.version());
}

#[tokio::test]
async fn a_signed_verdict_keeps_counts_day_and_issuers_but_no_vote_records() {
    let service = Service::start(&[]).await;
    let mut group = taggers(&service, &node(1), 2);
    group.extend(taggers(&service, &node(2), 1));
    let id = "page:retention.test/1";
    service
        .send_all(votes(&service, &group, id, "slop", Belongs))
        .await;
    service.filters.persist().unwrap();
    assert!(service.read("slop", "votes.json").contains(id));
    assert_eq!(
        service
            .read("slop", "authors.json")
            .matches("tagger_ref")
            .count(),
        3
    );

    service.release().await;
    assert!(!service.read("slop", "votes.json").contains(id));
    assert_eq!(service.read("slop", "authors.json"), "[]");
    let verdicts: Value = serde_json::from_str(&service.read("slop", "verdicts.json")).unwrap();
    let verdict = &verdicts[id];
    assert_eq!(verdict["direction"], "belongs");
    assert_eq!(
        (
            verdict["belongs"].as_u64(),
            verdict["does_not_belong"].as_u64()
        ),
        (Some(3), Some(0))
    );
    assert_eq!(verdict["taggers"], 3);
    assert_eq!(verdict["days"], json!([service.today()]));
    let mut issuers = vec![
        public(&node(1)),
        public(&fellow(&node(1), 1)),
        public(&node(2)),
    ];
    issuers.sort();
    assert_eq!(verdict["issuers"], json!(issuers));
    assert_eq!(
        service.entries("slop").await.get(id).map(String::as_str),
        Some("verdict")
    );

    // Releases carry no counts, days or issuers: only these manifest fields.
    let manifest: Value = reqwest::get(format!("{}/filters/slop/manifest", service.public))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let mut fields: Vec<&String> = manifest["manifest"].as_object().unwrap().keys().collect();
    fields.sort();
    assert_eq!(
        fields,
        [
            "bloom_sha256",
            "expires_at",
            "filter",
            "fp_one_in",
            "n",
            "seed",
            "tier",
            "version"
        ]
    );
}

/// After a release the label-tier filters' entries go to the node's index (D0045) under this
/// service's key; block filters' never.
#[tokio::test]
async fn a_release_sends_the_label_filters_entries_to_the_index() {
    use std::sync::{Arc, Mutex};

    let received: Arc<Mutex<Vec<common::OwnFilters>>> = Arc::default();
    let stored = received.clone();
    let index = crate::testutil::serve(axum::Router::new().route(
        "/own-filters",
        axum::routing::put(
            move |axum::Json(body): axum::Json<common::OwnFilters>| async move {
                stored.lock().unwrap().push(body);
                StatusCode::NO_CONTENT
            },
        ),
    ))
    .await;
    let service = Service::start(&[("MYRIAD_INDEX_URL", &index)]).await;
    let mut group = taggers(&service, &node(1), 2);
    group.extend(taggers(&service, &node(2), 1));
    let mut tags = votes(&service, &group, "page:good.test/1", "useful", Belongs);
    tags.extend(votes(&service, &group, "page:bad.test/1", "slop", Belongs));
    service.send_all(tags).await;
    service.release().await;
    let sent = received.lock().unwrap().pop().unwrap();
    assert_eq!(
        sent.key,
        signing::encode_key(&service.filters.key.verifying_key())
    );
    let mut names: Vec<&str> = sent.filters.iter().map(|l| l.filter.as_str()).collect();
    names.sort();
    assert_eq!(names, ["trans-friendly", "transphobic", "useful"]);
    let useful = sent.filters.iter().find(|l| l.filter == "useful").unwrap();
    assert_eq!(useful.ids, ["page:good.test/1"]);
    let manifest: Value = reqwest::get(format!("{}/filters/useful/manifest", service.public))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(manifest["manifest"]["version"], json!(useful.version));
}
