use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;
use reqwest::StatusCode;
use serde_json::json;

use common::TagDirection::Belongs;

use super::*;
use crate::testutil::{
    Service, Tagger, anonymous, fellow, node, public, root, root_var, taggers, votes,
};

/// A revocation list of `nodes` and `taggers` (wire form) signed by `by`.
fn revocations(by: &SigningKey, nodes: &[&SigningKey], taggers: &[&SigningKey]) -> RevocationList {
    let entry = |role, key: String| Revocation {
        role,
        key,
        reason: None,
        successor: None,
    };
    let revoked = nodes
        .iter()
        .map(|key| entry(CertificateRole::Node, public(key)))
        .chain(
            taggers
                .iter()
                .map(|key| entry(CertificateRole::Tagger, signing::key_hash(&public(key)))),
        )
        .collect();
    signing::sign_revocations(
        by,
        RevocationList {
            issuer_key: String::new(),
            day: 0,
            version: 0,
            revoked,
            delegations: Vec::new(),
            signature: String::new(),
        },
    )
}

/// An engine stand-in serving `GET /revocations`: the list held, or 404.
async fn fake_engine(held: Arc<Mutex<Option<RevocationList>>>) -> String {
    use axum::response::IntoResponse;
    let router = axum::Router::new().route(
        "/revocations",
        axum::routing::get(move || {
            let held = held.lock().unwrap().clone();
            async move {
                match held {
                    Some(list) => axum::Json(list).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}/revocations")
}

#[tokio::test]
async fn a_tagger_of_a_root_certified_node_counts_and_probation_runs_from_its_certificate() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    // Three taggers of one community node form no verdict (D0055); one each of three nodes do.
    let one_node: Vec<Tagger> = (0..3)
        .map(|_| Tagger::chained(&node(6), &root(), today - 8, today - 20))
        .collect();
    service
        .send_all(votes(
            &service,
            &one_node,
            "page:chain.test/0",
            "slop",
            Belongs,
        ))
        .await;
    let community: Vec<Tagger> = [node(6), fellow(&node(6), 1), fellow(&node(6), 2)]
        .iter()
        .map(|node| Tagger::chained(node, &root(), today - 8, today - 20))
        .collect();
    service
        .send_all(votes(
            &service,
            &community,
            "page:chain.test/1",
            "slop",
            Belongs,
        ))
        .await;
    assert_eq!(service.held("slop", "page:chain.test/1"), (3, 0));
    service.release().await;
    assert!(
        !service
            .entries("slop")
            .await
            .contains_key("page:chain.test/0")
    );
    assert_eq!(service.held("slop", "page:chain.test/0"), (3, 0));
    assert!(
        service
            .entries("slop")
            .await
            .contains_key("page:chain.test/1")
    );
    // A tagger certificate younger than the probation is a report, though its node's is older.
    let new = Tagger::chained(&node(6), &root(), today - 1, today - 20);
    let tag = new.tag("page:chain.test/2", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::ACCEPTED);
    assert_eq!(service.held("slop", "page:chain.test/2"), (0, 1));
    // Without a root configured, the same chain's node is no forwarder.
    let plain = Service::start(&[]).await;
    let tag = community[0].tag("page:chain.test/3", "slop", Belongs, today);
    assert_eq!(plain.send(&tag).await, StatusCode::FORBIDDEN);
    assert_eq!(plain.held("slop", "page:chain.test/3"), (0, 0));
}

#[tokio::test]
async fn chains_that_do_not_reach_the_root_are_refused_and_deeper_ones_too() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    // The node link signed by another key than the root's.
    let forged = Tagger::chained(&node(6), &node(7), today - 8, today - 20);
    // The node certificate expired (30 days), and one issued for another node.
    let expired = Tagger::chained(&node(6), &root(), today - 8, today - 40);
    let mut other = Tagger::chained(&node(6), &root(), today - 8, today - 20);
    other.certificate.issuer_certificate = Some(Box::new(signing::certify_role(
        &root(),
        CertificateRole::Node,
        &public(&node(7)),
        today - 20,
    )));
    for (n, tagger) in [forged, expired, other].iter().enumerate() {
        let id = format!("page:report.test/{n}");
        let tag = tagger.tag(&id, "slop", Belongs, today);
        assert_eq!(service.send(&tag).await, StatusCode::FORBIDDEN, "{n}");
        assert_eq!(service.held("slop", &id), (0, 0), "{n}");
    }
    // An expired tagger certificate is no certificate.
    let old = Tagger::chained(&node(6), &root(), today - 95, today - 20);
    let tag = old.tag("page:report.test/9", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::BAD_REQUEST);
    // Two levels below the root: refused, as D0073 has one.
    let mut deep = Tagger::chained(&node(6), &node(7), today - 8, today - 20);
    deep.certificate
        .issuer_certificate
        .as_mut()
        .unwrap()
        .issuer_certificate = Some(Box::new(signing::certify_role(
        &root(),
        CertificateRole::Node,
        &public(&node(7)),
        today - 20,
    )));
    let tag = deep.tag("page:report.test/10", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn node_certificates_and_node_keys_are_refused_as_taggers() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    // A node certificate used as a tagger's, signed by the node key it certifies.
    let node_certificate =
        signing::certify_role(&root(), CertificateRole::Node, &public(&node(6)), today - 8);
    let mut tag = anonymous("page:node.test/1", "slop", Belongs, today);
    signing::sign_tag(&node(6), node_certificate, &mut tag);
    assert_eq!(service.send(&tag).await, StatusCode::BAD_REQUEST);
    // Tagger certificates for node keys: an accepted issuer's, the root's, the issuer's own.
    for key in [node(2), root(), node(1)] {
        let tagger = Tagger::with_key(key, &node(1), today - 8);
        let tag = tagger.tag("page:node.test/2", "slop", Belongs, today);
        assert_eq!(service.send(&tag).await, StatusCode::BAD_REQUEST);
    }
    // A chain's node key, once a chain through it was seen.
    let community = Tagger::chained(&node(6), &root(), today - 8, today - 20);
    let tag = community.tag("page:node.test/3", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::ACCEPTED);
    let tagger = Tagger::with_key(node(6), &node(1), today - 8);
    let tag = tagger.tag("page:node.test/4", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::BAD_REQUEST);
    assert_eq!(service.held("slop", "page:node.test/4"), (0, 0));
}

#[tokio::test]
async fn revoked_keys_are_refused_after_the_next_list_and_a_forged_list_is_ignored() {
    let served = Arc::new(Mutex::new(None));
    let url = fake_engine(served.clone()).await;
    let service = Service::start(&[
        ("MYRIAD_ROOT", &root_var()),
        ("MYRIAD_REVOCATIONS_URL", &url),
        ("MYRIAD_ROOT_POLL_SECS", "1"),
    ])
    .await;
    tokio::spawn(follow(service.filters.clone()));
    let today = service.today();
    let community: Vec<Tagger> = (0..3)
        .map(|_| Tagger::chained(&node(6), &root(), today - 8, today - 20))
        .collect();
    let direct = Tagger::new(&node(1), today - 8);
    service
        .send_all(votes(
            &service,
            &community[..2],
            "page:revoked.test/1",
            "slop",
            Belongs,
        ))
        .await;
    assert_eq!(service.held("slop", "page:revoked.test/1"), (2, 0));

    // Signed by another key than the root's: ignored.
    *served.lock().unwrap() = Some(revocations(&node(7), &[&node(6)], &[&direct.key]));
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let tag = direct.tag("page:revoked.test/2", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::ACCEPTED);
    assert_eq!(service.held("slop", "page:revoked.test/1"), (2, 0));

    *served.lock().unwrap() = Some(revocations(&root(), &[&node(6)], &[&direct.key]));
    let deadline = Instant::now() + Duration::from_secs(5);
    while service.held("slop", "page:revoked.test/1").0 > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The revoked node's pending votes are reports now, and its taggers' new tags refused.
    assert_eq!(service.held("slop", "page:revoked.test/1"), (0, 2));
    let tag = community[2].tag("page:revoked.test/1", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::FORBIDDEN);
    let tag = direct.tag("page:revoked.test/3", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::FORBIDDEN);
    // Another tagger of the same direct issuer still counts.
    let other = Tagger::new(&node(1), today - 8);
    let tag = other.tag("page:revoked.test/3", "slop", Belongs, today);
    assert_eq!(service.send(&tag).await, StatusCode::ACCEPTED);
    assert_eq!(service.held("slop", "page:revoked.test/3"), (1, 0));
}

#[tokio::test]
async fn a_pinned_node_the_root_revoked_is_refused_and_named_for_the_dashboard() {
    let peers = format!("http://engine-5:29174 high {}", public(&node(5)));
    let service = Service::start(&[("MYRIAD_ROOT", &root_var()), ("MYRIAD_PEERS", &peers)]).await;
    let pins = || async {
        let response = service
            .maintainer_request(reqwest::Method::GET, "/community/revoked-pins")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json::<Vec<String>>().await.unwrap()
    };
    assert!(pins().await.is_empty());
    let pinned = Tagger::new(&node(5), service.today() - 8);
    let tag = pinned.tag("page:pinned.test/1", "slop", Belongs, service.today());
    assert_eq!(service.send(&tag).await, StatusCode::ACCEPTED);

    assert!(take(&service.filters, revocations(&root(), &[&node(5)], &[])).unwrap());
    // The revocation wins over the pin, and the pin is named.
    let tag = pinned.tag("page:pinned.test/2", "slop", Belongs, service.today());
    assert_eq!(service.send(&tag).await, StatusCode::FORBIDDEN);
    assert_eq!(pins().await, [public(&node(5))]);
    let without_token = service
        .http
        .get(format!("{}/community/revoked-pins", service.maintainer))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(without_token, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn chain_votes_survive_a_restart_and_a_revoked_nodes_become_reports() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    let community: Vec<Tagger> = (0..2)
        .map(|_| Tagger::chained(&node(6), &root(), today - 8, today - 20))
        .collect();
    service
        .send_all(votes(
            &service,
            &community,
            "page:restart.test/1",
            "slop",
            Belongs,
        ))
        .await;
    service.filters.persist().unwrap();
    assert!(
        service
            .read("slop", "authors.json")
            .contains(&public(&root()))
    );

    let restarted = service.restart(&[("MYRIAD_ROOT", &root_var())]).await;
    assert_eq!(restarted.held("slop", "page:restart.test/1"), (2, 0));
    let list = revocations(&root(), &[&node(6)], &[]);
    assert!(take(&restarted.filters, list.clone()).unwrap());
    assert!(!take(&restarted.filters, list).unwrap(), "nothing new");
    assert_eq!(restarted.held("slop", "page:restart.test/1"), (0, 2));
    restarted.filters.persist().unwrap();

    // The revocations are kept across a restart.
    let again = service.restart(&[("MYRIAD_ROOT", &root_var())]).await;
    assert_eq!(again.held("slop", "page:restart.test/1"), (0, 2));
    let tag = community[0].tag("page:restart.test/2", "slop", Belongs, today);
    assert_eq!(again.send(&tag).await, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn a_block_filter_delegated_to_another_holder_takes_no_tags_and_builds_no_release() {
    let old = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let group = taggers(&old, &node(1), 3);
    old.send_all(votes(&old, &group, "page:slop.test/1", "slop", Belongs))
        .await;
    old.release().await;
    let version = old.served_version("slop").await.unwrap();
    let delegation = |holder: &SigningKey, day: u32| Delegation {
        filter: "slop".into(),
        holder_key: public(holder),
        url: "https://filters.new.test:29175".into(),
        day,
        successors: Vec::new(),
        compromised: Vec::new(),
    };
    let today = old.today();
    // Versions as the root sets them, the unix seconds of signing; all of the same day.
    let list = |version: u64, delegations| {
        signing::sign_revocations(
            &root(),
            RevocationList {
                issuer_key: String::new(),
                day: today,
                version,
                revoked: Vec::new(),
                delegations,
                signature: String::new(),
            },
        )
    };
    // A delegation to this host itself changes nothing.
    let own = old.filters.key.clone();
    let morning = list(100, vec![delegation(&own, today)]);
    take(&old.filters, morning.clone()).unwrap();
    let tag = group[0].tag("page:slop.test/2", "slop", Belongs, today);
    assert_eq!(old.send(&tag).await, StatusCode::ACCEPTED);

    take(&old.filters, list(200, vec![delegation(&node(9), today)])).unwrap();
    let tag = group[1].tag("page:slop.test/3", "slop", Belongs, today);
    assert_eq!(old.send(&tag).await, StatusCode::CONFLICT);
    let body = old.conflict(&tag).await;
    assert_eq!(body.error, common::Conflict::Delegated);
    // The morning's list replayed in the afternoon does not revert the handover (review C5).
    take(&old.filters, morning.clone()).unwrap();
    assert_eq!(old.send(&tag).await, StatusCode::CONFLICT);
    // Label filters are not delegated: their tags still land.
    let tag = group[1].tag("page:slop.test/3", "useful", Belongs, today);
    assert_eq!(old.send(&tag).await, StatusCode::ACCEPTED);
    // No new release of the filter; the last one is served until it expires.
    old.clock.fetch_add(10, Ordering::SeqCst);
    old.release().await;
    assert_eq!(old.served_version("slop").await, Some(version));
    // The delegations and their version survive a restart: the replay still changes nothing.
    let restarted = old.restart(&[("MYRIAD_ROOT", &root_var())]).await;
    take(&restarted.filters, morning).unwrap();
    let tag = group[2].tag("page:slop.test/4", "slop", Belongs, today);
    assert_eq!(restarted.send(&tag).await, StatusCode::CONFLICT);
    // Handed back the same day by a newer list, it takes tags again.
    take(&restarted.filters, list(300, vec![delegation(&own, today)])).unwrap();
    assert_eq!(restarted.send(&tag).await, StatusCode::ACCEPTED);
}

#[test]
fn delegations_saved_before_versions_still_load() {
    let dir = tempfile::tempdir().unwrap();
    let delegation =
        json!([{ "filter": "slop", "holder_key": public(&node(9)), "url": "u", "day": 3 }]);
    std::fs::write(dir.path().join("delegations.json"), delegation.to_string()).unwrap();
    let revoked = Revoked::load(dir.path()).unwrap();
    assert_eq!(
        revoked.delegation("slop").map(|d| d.holder_key.as_str()),
        Some(public(&node(9)).as_str())
    );
}
