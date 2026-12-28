use std::sync::atomic::Ordering;

use reqwest::StatusCode;
use serde_json::Value;

use common::TagDirection::Belongs;
use common::{Delegation, RevocationList, Successor, signing};

use super::*;
use crate::community::take;
use crate::testutil::{Service, node, public, root, root_var, taggers, votes};

/// The root's list of `version` with one delegation of `slop`: holder 1 `(key, url)`, then the
/// `successors`, and the `compromised` keys.
fn order(
    service: &Service,
    version: u64,
    first: (&str, &str),
    successors: &[(&str, &str)],
    compromised: &[&str],
) -> RevocationList {
    let delegation = Delegation {
        filter: "slop".into(),
        holder_key: first.0.into(),
        url: first.1.into(),
        day: service.today(),
        successors: successors
            .iter()
            .map(|(key, url)| Successor {
                holder_key: (*key).into(),
                url: (*url).into(),
            })
            .collect(),
        compromised: compromised.iter().map(|key| key.to_string()).collect(),
    };
    signing::sign_revocations(
        &root(),
        RevocationList {
            issuer_key: String::new(),
            day: service.today(),
            version,
            revoked: Vec::new(),
            delegations: vec![delegation],
            signature: String::new(),
        },
    )
}

/// Releases and returns the version `service` serves of `slop`.
async fn release(service: &Service) -> Option<u64> {
    service.release().await;
    service.served_version("slop").await
}

#[tokio::test]
async fn a_second_holder_takes_tags_and_releases_only_after_the_first_is_silent_for_the_set_time() {
    let vars = [
        ("MYRIAD_ROOT", root_var()),
        ("MYRIAD_HOLDER_SILENCE_SECS", "60".to_owned()),
    ];
    let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let strong = Service::start(&vars).await;
    let pi = Service::start(&vars).await;
    let group = taggers(&strong, &node(1), 3);
    strong
        .send_all(votes(&strong, &group, "page:slop.test/1", "slop", Belongs))
        .await;
    assert!(release(&strong).await.is_some());

    let (strong_key, pi_key) = (
        strong.filters.public_key.clone(),
        pi.filters.public_key.clone(),
    );
    let both = |version, strong_url: &str| {
        order(
            &pi,
            version,
            (&strong_key, strong_url),
            &[(&pi_key, &pi.public)],
            &[],
        )
    };
    take(&pi.filters, both(100, &strong.public)).unwrap();
    // Every holder in the order takes the filter's tags.
    let group = taggers(&pi, &node(1), 3);
    for tag in votes(&pi, &group, "page:slop.test/2", "slop", Belongs) {
        assert_eq!(pi.send(&tag).await, StatusCode::ACCEPTED);
    }
    let http = reqwest::Client::new();
    // Not asked yet, then answering: the second holder waits.
    assert_eq!(release(&pi).await, None);
    ask(&pi.filters, &http).await;
    assert_eq!(release(&pi).await, None);

    // The first holder goes silent: within the set time the second still waits, after it
    // releases.
    take(&pi.filters, both(200, "http://127.0.0.1:1")).unwrap();
    ask(&pi.filters, &http).await;
    ask(&pi.filters, &http).await;
    assert_eq!(release(&pi).await, None);
    pi.clock.fetch_add(59, Ordering::SeqCst);
    ask(&pi.filters, &http).await;
    assert_eq!(release(&pi).await, None);
    pi.clock.fetch_add(1, Ordering::SeqCst);
    let released = release(&pi).await;
    assert!(released.is_some(), "the second holder releases");

    // The first answers again (a split healed): the second stops releasing at once.
    take(&pi.filters, both(300, &strong.public)).unwrap();
    ask(&pi.filters, &http).await;
    pi.clock.fetch_add(10, Ordering::SeqCst);
    assert_eq!(release(&pi).await, released, "no new release");

    // A stranger's key at the first holder's address: the manifest there is not signed by
    // it, so that holder counts as silent.
    let stranger = public(&node(77));
    let squatted = order(
        &pi,
        400,
        (&stranger, &strong.public),
        &[(&pi_key, &pi.public)],
        &[],
    );
    take(&pi.filters, squatted).unwrap();
    ask(&pi.filters, &http).await;
    pi.clock.fetch_add(60, Ordering::SeqCst);
    assert!(release(&pi).await > released);

    // A host the order does not name builds no release and takes no tags.
    take(
        &pi.filters,
        order(&pi, 500, (&strong_key, &strong.public), &[], &[]),
    )
    .unwrap();
    pi.clock.fetch_add(10, Ordering::SeqCst);
    let away = release(&pi).await;
    pi.clock.fetch_add(10, Ordering::SeqCst);
    assert_eq!(release(&pi).await, away);
    let tag = group[0].tag("page:slop.test/3", "slop", Belongs, pi.today());
    assert_eq!(pi.send(&tag).await, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_first_holder_that_serves_only_an_expired_manifest_counts_as_silent() {
    let vars = [
        ("MYRIAD_ROOT", root_var()),
        ("MYRIAD_HOLDER_SILENCE_SECS", "60".to_owned()),
        ("MYRIAD_RELEASE_TTL_SECS", "1000".to_owned()),
    ];
    let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let strong = Service::start(&vars).await;
    let pi = Service::start(&vars).await;
    let group = taggers(&strong, &node(1), 3);
    strong
        .send_all(votes(&strong, &group, "page:slop.test/1", "slop", Belongs))
        .await;
    assert!(release(&strong).await.is_some());
    let (strong_key, pi_key) = (
        strong.filters.public_key.clone(),
        pi.filters.public_key.clone(),
    );
    let both = order(
        &pi,
        100,
        (&strong_key, &strong.public),
        &[(&pi_key, &pi.public)],
        &[],
    );
    take(&pi.filters, both).unwrap();
    let http = reqwest::Client::new();
    ask(&pi.filters, &http).await;
    assert_eq!(release(&pi).await, None, "the first holder answers");

    // The first holder stopped re-signing (or its old answer is replayed): past its expiry
    // the signed manifest no longer holds the second one back.
    pi.clock.fetch_add(1000, Ordering::SeqCst);
    ask(&pi.filters, &http).await;
    pi.clock.fetch_add(60, Ordering::SeqCst);
    ask(&pi.filters, &http).await;
    assert!(release(&pi).await.is_some(), "the second holder releases");
}

#[tokio::test]
async fn a_record_from_a_holder_the_root_marked_compromised_is_refused() {
    let vars = [("MYRIAD_ROOT", root_var())];
    let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let old = Service::start(&vars).await;
    let new = Service::start(&vars).await;
    let group = taggers(&old, &node(1), 3);
    old.send_all(votes(&old, &group, "page:slop.test/1", "slop", Belongs))
        .await;
    old.release().await;
    let record: Value = old
        .maintainer_request(reqwest::Method::GET, "/filters/slop/record")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let (old_key, new_key) = (
        old.filters.public_key.clone(),
        new.filters.public_key.clone(),
    );
    let moved = order(&new, 100, (&new_key, &new.public), &[], &[&old_key]);
    take(&new.filters, moved).unwrap();
    let (status, reason) = new
        .post_text("/filters/slop/record", Some(record.clone()))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{reason}");

    // Without the mark, the same record is taken.
    take(
        &new.filters,
        order(&new, 200, (&new_key, &new.public), &[], &[]),
    )
    .unwrap();
    let (status, reason) = new.post_text("/filters/slop/record", Some(record)).await;
    assert_eq!(status, StatusCode::OK, "{reason}");
}
