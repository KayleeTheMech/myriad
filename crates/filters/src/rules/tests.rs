use reqwest::StatusCode;
use serde_json::json;

use super::*;
use crate::testutil::{Service, Tagger, node, public, taggers, votes};

#[test]
fn wilson_bound_matches_the_plan() {
    // Plan 2.4: 100 unanimous pages give a 95 % lower bound of 0.963.
    let (lower, upper) = wilson(100, 100);
    assert!((lower - 0.963).abs() < 0.001, "{lower}");
    assert!((upper - 1.0).abs() < 1e-9);
    // Reaching 0.99 needs about 380 unanimous pages.
    assert!(wilson(375, 375).0 < 0.99 && wilson(385, 385).0 >= 0.99);
}

#[tokio::test]
async fn three_taggers_of_one_issuer_form_no_verdict_and_three_issuers_do() {
    let service = Service::start(&[]).await;
    let today = service.today();
    let one_issuer: Vec<Tagger> = (0..3).map(|_| Tagger::new(&node(1), today - 8)).collect();
    let mut tags = votes(&service, &one_issuer, "page:issuer.test/1", "slop", Belongs);
    tags.extend(votes(
        &service,
        &taggers(&service, &node(1), 3),
        "page:issuer.test/2",
        "slop",
        Belongs,
    ));
    // Node 1's taggers split, so node 1 casts no vote: two issuer votes are too few.
    let mut split = taggers(&service, &node(1), 3);
    split.push(Tagger::new(&node(1), today - 8));
    let mut split_tags = votes(&service, &split, "page:issuer.test/3", "slop", Belongs);
    split_tags[3] = split[3].tag("page:issuer.test/3", "slop", DoesNotBelong, today);
    tags.extend(split_tags);
    service.send_all(tags).await;
    service.release().await;
    let entries = service.entries("slop").await;
    assert!(!entries.contains_key("page:issuer.test/1"));
    assert!(entries.contains_key("page:issuer.test/2"));
    assert!(!entries.contains_key("page:issuer.test/3"));
    assert_eq!(service.held("slop", "page:issuer.test/1"), (3, 0));

    // A raised cap counts each of one issuer's taggers, as before D0055.
    let raised = Service::start(&[("MYRIAD_VOTES_PER_ISSUER", "100")]).await;
    raised
        .send_all(votes(
            &raised,
            &one_issuer,
            "page:issuer.test/1",
            "slop",
            Belongs,
        ))
        .await;
    raised.release().await;
    assert!(
        raised
            .entries("slop")
            .await
            .contains_key("page:issuer.test/1")
    );
    // A cap of 2 counts two of one issuer's three: with one more issuer's vote, three.
    let two = Service::start(&[("MYRIAD_VOTES_PER_ISSUER", "2")]).await;
    let mut tags = votes(&two, &one_issuer, "page:issuer.test/4", "slop", Belongs);
    tags.extend(votes(
        &two,
        &one_issuer,
        "page:issuer.test/5",
        "slop",
        Belongs,
    ));
    tags.push(Tagger::new(&node(2), today - 8).tag("page:issuer.test/5", "slop", Belongs, today));
    two.send_all(tags).await;
    two.release().await;
    let entries = two.entries("slop").await;
    assert!(!entries.contains_key("page:issuer.test/4"));
    assert!(entries.contains_key("page:issuer.test/5"));
}

#[tokio::test]
async fn a_change_to_a_listed_page_needs_a_high_trust_vote() {
    let service = Service::start(&[]).await;
    let id = "page:change.test/1";
    service
        .send_all(votes(
            &service,
            &taggers(&service, &node(1), 3),
            id,
            "slop",
            Belongs,
        ))
        .await;
    service.release().await;
    assert!(service.entries("slop").await.contains_key(id));

    // Normal-trust majorities can neither remove it nor give it the conflicting label.
    let against = taggers(&service, &node(2), 4);
    let mut tags = votes(&service, &against, id, "slop", DoesNotBelong);
    tags.extend(votes(&service, &against[..3], id, "useful", Belongs));
    service.send_all(tags).await;
    service.release().await;
    assert!(service.entries("slop").await.contains_key(id));
    assert!(!service.entries("useful").await.contains_key(id));
    let review = service.review().await;
    assert!(
        Service::in_review(&review, "slop", id, "needs_high_trust"),
        "{review:?}"
    );
    assert!(
        Service::in_review(&review, "useful", id, "needs_high_trust"),
        "{review:?}"
    );

    // With a high-trust vote in the majority, the change goes through.
    let high = Tagger::new(&node(1), service.today() - 8);
    let trust = json!({ "tagger_key": public(&high.key), "trust": "high" });
    assert_eq!(
        service
            .maintain(reqwest::Method::PUT, "/taggers", trust)
            .await,
        StatusCode::NO_CONTENT
    );
    service
        .send_all(vec![high.tag(id, "slop", DoesNotBelong, service.today())])
        .await;
    service.release().await;
    assert!(!service.entries("slop").await.contains_key(id));
    assert!(!service.fetch("slop").await.bloom.contains(id));
}

#[tokio::test]
async fn reference_entries_do_not_change_through_votes() {
    let service = Service::start(&[]).await;
    let id = "page:en.wikipedia.test:7100/wiki/Reference";
    let reference = json!({ "ids": [id] });
    assert_eq!(
        service
            .maintain(
                reqwest::Method::PUT,
                "/filters/transphobic/reference",
                reference.clone()
            )
            .await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        service
            .maintain(reqwest::Method::PUT, "/filters/slop/reference", reference)
            .await,
        StatusCode::BAD_REQUEST
    );
    let high = taggers(&service, &node(1), 3);
    for tagger in &high {
        let trust = json!({ "tagger_key": public(&tagger.key), "trust": "high" });
        service
            .maintain(reqwest::Method::PUT, "/taggers", trust)
            .await;
    }
    let mut tags = votes(&service, &high, id, "transphobic", DoesNotBelong);
    tags.extend(votes(
        &service,
        &taggers(&service, &node(2), 3),
        id,
        "trans-friendly",
        Belongs,
    ));
    service.send_all(tags).await;
    service.release().await;
    let review = service.review().await;
    assert!(
        Service::in_review(&review, "transphobic", id, "contests_reference"),
        "{review:?}"
    );
    assert!(
        Service::in_review(&review, "trans-friendly", id, "needs_high_trust"),
        "{review:?}"
    );
    assert_eq!(
        service
            .entries("transphobic")
            .await
            .get(id)
            .map(String::as_str),
        Some("reference")
    );
    assert!(service.entries("trans-friendly").await.is_empty());
    for filter in ["transphobic", "transphobic-reference"] {
        assert!(service.fetch(filter).await.bloom.contains(id), "{filter}");
    }
    // Re-opening touches verdicts only.
    assert_eq!(service.reopen(json!({ "id": id })).await, 0);
    assert!(
        service
            .entries("transphobic-reference")
            .await
            .contains_key(id)
    );
}

#[tokio::test]
async fn a_domain_in_a_reference_set_is_released_as_a_domain_entry() {
    let service = Service::start(&[]).await;
    let domain = "domain:labelled.test";
    let reference = json!({ "ids": [domain, "page:other.test/p"] });
    assert_eq!(
        service
            .maintain(
                reqwest::Method::PUT,
                "/filters/transphobic/reference",
                reference
            )
            .await,
        StatusCode::NO_CONTENT
    );
    service.release().await;
    assert_eq!(
        service
            .entries("transphobic")
            .await
            .get(domain)
            .map(String::as_str),
        Some("reference")
    );
    for filter in ["transphobic", "transphobic-reference"] {
        let release = service.fetch(filter).await;
        assert!(release.bloom.contains(domain), "{filter}");
        assert!(release.bloom.contains("page:other.test/p"), "{filter}");
    }
}

#[tokio::test]
async fn the_veto_sends_a_domain_to_review_instead_of_culling_it() {
    let service = Service::start(&[("MYRIAD_TAG_DOMAIN_CAP", "1000")]).await;
    let group = taggers(&service, &node(1), 3);
    let high = Tagger::new(&node(2), service.today() - 8);
    let trust = json!({ "tagger_key": public(&high.key), "trust": "high" });
    service
        .maintain(reqwest::Method::PUT, "/taggers", trust)
        .await;
    let favored = json!({ "ids": ["domain:favor.test"] });
    service
        .maintain(reqwest::Method::PUT, "/filters/useful/reference", favored)
        .await;

    let mut tags = Vec::new();
    for domain in ["cull.test", "veto.test", "favor.test"] {
        for page in 0..100 {
            let id = format!("page:{domain}/{page}");
            tags.extend(votes(&service, &group, &id, "slop", Belongs));
        }
    }
    // One useful page each: 100 of 101 is a slop share of 0.990 and a useful share of 0.0099.
    tags.extend(votes(
        &service,
        &group,
        "page:cull.test/100",
        "useful",
        Belongs,
    ));
    tags.extend(votes(
        &service,
        &group[..2],
        "page:veto.test/100",
        "useful",
        Belongs,
    ));
    tags.push(high.tag("page:veto.test/100", "useful", Belongs, service.today()));
    service.send_all(tags).await;
    service.release().await;

    let entries = service.entries("slop").await;
    assert_eq!(
        entries.get("domain:cull.test").map(String::as_str),
        Some("cull")
    );
    assert!(!entries.contains_key("domain:veto.test"));
    assert!(!entries.contains_key("domain:favor.test"));
    let review = service.review().await;
    assert!(
        Service::in_review(&review, "slop", "domain:veto.test", "cull_vetoed"),
        "{review:?}"
    );
    assert!(
        Service::in_review(&review, "slop", "domain:favor.test", "cull_vetoed"),
        "{review:?}"
    );
    assert!(!review.iter().any(|(_, id, _)| id == "domain:cull.test"));
    assert!(
        service
            .fetch("slop")
            .await
            .bloom
            .contains("domain:cull.test")
    );
}
