//! One counted vote per issuing node (D0055, `MYRIAD_VOTES_PER_ISSUER` 1, the production default),
//! on the running compose nodes. Run only by the per-issuer phase of `make feature-test`, which
//! restarts filters-1 with that cap, `MYRIAD_VERDICT_MIN_VOTES=2` and probation 0 (the users'
//! certificates are issued today); compose otherwise lifts the cap to 1000 for the filters tests.
//!
//! Observed: three users registered on node 1, each with a certificate node 1's key signed, vote
//! `transphobic` on one fresh page through `POST /tags/submit`; filters-1 accepts all three votes,
//! yet the next release does not hold the page (the three count as one issuer's vote, below the
//! minimum of 2). Then one user registered on node 2 votes the same page: the next release holds
//! it as a `verdict`, the count of two distinct issuers.
//! Not observed: three issuers at the default minimum of 3. Only nodes 1 and 2 are accepted
//! issuers here (node 2 is pinned `high` in filters-1's `MYRIAD_PEERS`; node 3 counts only once it
//! joined the community, and `pyramid` revokes it after joining), and `revocation` revokes node 2,
//! so the phase runs before both and uses the minimum of 2. The crawled-id evidence check is off
//! in compose, so the page needs no crawl.

mod support;

use reqwest::StatusCode;
use serde_json::{Value, json};

use common::{Certificate, Tag, signing, today};

use support::taggers::{entries, eventually, page_id, release};
use support::users::{User, compose, post_to, register_at};
use support::{client, node};

const FILTER: &str = "transphobic";

/// Fails unless filters-1 runs with the phase's settings: a plain `cargo test --ignored` would run
/// with the cap of 1000 and prove nothing.
fn require_cap_of_one() {
    let config = compose(&["exec", "-T", "filters-1", "filters", "config"]);
    for setting in [
        "votes_per_issuer = \"1\"",
        "verdict_min_votes = \"2\"",
        "tag_probation_days = \"0\"",
    ] {
        assert!(
            config.contains(setting),
            "filters-1 lacks {setting}; run `make feature-test` (its per-issuer phase restarts \
             filters-1 with MYRIAD_VOTES_PER_ISSUER=1, MYRIAD_VERDICT_MIN_VOTES=2 and \
             MYRIAD_TAG_PROBATION_DAYS=0):\n{config}"
        );
    }
}

/// Queues `user`'s vote on `url` at node `n` and submits it signed with the user's tagger key
/// and `certificate`; the answer's accepted and rejected counts.
async fn signed_vote(n: u16, user: &User, certificate: &Certificate, url: &str) -> (u64, u64) {
    let (status, text) = post_to(
        n,
        "/tags",
        json!({ "url": url, "filter": FILTER, "action": "belongs", "user": user.name }),
    )
    .await;
    assert!(status.is_success(), "{status} {text}");
    let pending = format!("{}/tags/pending?user={}", node(n).engine(), user.name);
    let groups: Value = support::json(client().get(pending)).await;
    let group = &groups[0];
    let maintainer = group["maintainer"].as_str().unwrap();
    let queued = &group["tags"][0];
    let mut tag = Tag {
        id: queued["id"].as_str().unwrap().to_owned(),
        filter: queued["filter"].as_str().unwrap().to_owned(),
        direction: serde_json::from_value(queued["direction"].clone()).unwrap(),
        day: today(),
        certificate: None,
        signature: None,
    };
    tag.signature = Some(signing::sign(&user.key, &tag.signed_bytes()));
    let (status, text) = post_to(
        n,
        "/tags/submit",
        json!({
            "maintainer": maintainer,
            "user": user.name,
            "certificate": certificate,
            "signed": [serde_json::to_value(&tag).unwrap()],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let answer: Value = serde_json::from_str(&text).unwrap();
    let count = |field: &str| answer[field].as_u64().unwrap();
    (count("accepted"), count("rejected"))
}

#[tokio::test]
#[ignore = "needs the nodes with filters-1 at one vote per issuer: make feature-test"]
async fn three_users_of_one_issuer_form_no_verdict_and_a_second_issuer_completes_it() {
    require_cap_of_one();
    let url = format!(
        "http://blog.test:29900/per-issuer-{}",
        signing::nonce().to_ascii_lowercase()
    );
    let id = page_id(&url);

    for i in 0..3 {
        let user = User::new(&format!("issuer1-{i}"));
        let certificate = register_at(1, &user).await;
        assert_eq!(
            signed_vote(1, &user, &certificate, &url).await,
            (1, 0),
            "filters-1 refused node 1 user {i}'s vote"
        );
    }
    release().await;
    assert!(
        !entries(FILTER).await.contains_key(&id),
        "three votes of one issuer made a verdict at a cap of 1"
    );

    let user = User::new("issuer2");
    let certificate = register_at(2, &user).await;
    assert_eq!(
        signed_vote(2, &user, &certificate, &url).await,
        (1, 0),
        "filters-1 refused node 2's vote: node 2 is no accepted issuer"
    );
    release().await;
    let verdict = eventually(|| async {
        release().await;
        entries(FILTER).await.get(&id).map(String::as_str) == Some("verdict")
    })
    .await;
    assert!(
        verdict,
        "two issuers made no verdict: {:?}",
        entries(FILTER).await.get(&id)
    );
}
