//! Browser tagger keys (D0076) against node 1 and filters-1 of the running compose
//! nodes: a key certified through the user login, a tag signed with it and forwarded by the
//! engine, refusals of signatures and certificates that do not belong together, and what the
//! issuer keeps. The browser is played by Rust over the same bytes (`Tag::signed_bytes`), which
//! `crates/web/static/tag-vectors.json` ties to the browser script. Start them with
//! `make feature-test`.

mod support;

use ed25519_dalek::SigningKey;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use common::{Certificate, TagDirection, signing, today};

use support::taggers::{maintainer, random_key};
use support::users::{User, compose, post, register};
use support::{client, node};

/// This run's visitor id: every tag route names a caller (D0079).
fn visitor() -> &'static str {
    static VISITOR: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VISITOR.get_or_init(|| format!("tagger-test-{}", signing::nonce()))
}

/// Queues a local tag on `transphobic` for a page of this run and returns its id.
async fn queue_tag() -> String {
    let url = format!("http://blog.test:29900/tagger-{}", signing::nonce());
    let (status, text) = post(
        "/tags",
        json!({ "url": url, "filter": "transphobic", "action": "belongs", "visitor": visitor() }),
    )
    .await;
    assert!(status.is_success(), "{status} {text}");
    format!("page:{}", common::canonical_page_id(&url).unwrap())
}

/// filters-1's maintainer and the queued tag of `id`, as the consent page shows them.
async fn pending(id: &str) -> Option<(String, Value)> {
    let url = format!("{}/tags/pending?visitor={}", node(1).engine(), visitor());
    let groups: Value = support::json(client().get(url)).await;
    groups.as_array().unwrap().iter().find_map(|group| {
        let tags = group["tags"].as_array().unwrap();
        let tag = tags.iter().find(|tag| tag["id"] == id)?;
        let maintainer = group["maintainer"].as_str().unwrap().to_owned();
        Some((maintainer, tag.clone()))
    })
}

/// The queued tag's wire fields signed by `key`, with today's day as the browser signs.
fn signed(tag: &Value, key: &SigningKey) -> Value {
    let direction: TagDirection = serde_json::from_value(tag["direction"].clone()).unwrap();
    let mut tag = common::Tag {
        id: tag["id"].as_str().unwrap().to_owned(),
        filter: tag["filter"].as_str().unwrap().to_owned(),
        direction,
        day: today(),
        certificate: None,
        signature: None,
    };
    tag.signature = Some(signing::sign(key, &tag.signed_bytes()));
    serde_json::to_value(&tag).unwrap()
}

async fn submit(maintainer: &str, certificate: &Certificate, tag: Value) -> (StatusCode, String) {
    post(
        "/tags/submit",
        json!({
            "maintainer": maintainer,
            "visitor": visitor(),
            "certificate": certificate,
            "signed": [tag],
        }),
    )
    .await
}

/// Accepted and rejected tags of a 200 answer to `/tags/submit`.
fn counts((status, text): (StatusCode, String)) -> (u64, u64) {
    assert_eq!(status, StatusCode::OK, "{text}");
    let answer: Value = serde_json::from_str(&text).unwrap();
    let count = |field: &str| answer[field].as_u64().unwrap();
    (count("accepted"), count("rejected"))
}

#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn a_browser_key_certified_by_login_signs_tags_the_engine_forwards_and_filters_attributes() {
    let (alice, bob) = (User::new("alice"), User::new("bob"));
    let alice_certificate = register(&alice).await;
    let bob_certificate = register(&bob).await;
    assert_eq!(alice_certificate.tagger_key, alice.tagger_key());
    assert_eq!(
        alice_certificate.issuer_key,
        signing::encode_key(&support::taggers::node_key(1).verifying_key())
    );

    let id = queue_tag().await;
    let (maintainer_url, tag) = pending(&id).await.expect("the tag is queued");

    // Bob's key under Alice's certificate, and Alice's key under Bob's: refused, nothing sent.
    let mismatched = [
        (&alice_certificate, &bob.key),
        (&bob_certificate, &alice.key),
    ];
    for (certificate, key) in mismatched {
        let (status, text) = submit(&maintainer_url, certificate, signed(&tag, key)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert!(pending(&id).await.is_some(), "a refused tag left the queue");
    }

    let by_alice = |tag: &Value| signed(tag, &alice.key);
    let sent = submit(&maintainer_url, &alice_certificate, by_alice(&tag)).await;
    assert_eq!(counts(sent), (1, 0));
    assert!(pending(&id).await.is_none(), "the sent tag is still queued");

    // filters-1 attributes the vote to Alice's key: once that key is banned, her next tag is
    // refused there. A fresh certificate is in probation, so a counted verdict cannot show here.
    let ban = json!({ "tagger_key": alice.tagger_key() });
    maintainer(Method::POST, "/bans", ban).await;
    let second = queue_tag().await;
    let (_, tag) = pending(&second).await.expect("the second tag is queued");
    let sent = submit(&maintainer_url, &alice_certificate, by_alice(&tag)).await;
    assert_eq!(counts(sent), (0, 1));

    // A new certificate revokes the previous one at the node.
    let renewed = random_key();
    let (status, text) = post(
        "/users/recertify",
        json!({
            "user": bob.name,
            "login": bob.login,
            "tagger_key": signing::encode_key(&renewed.verifying_key()),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let third = queue_tag().await;
    let (_, tag) = pending(&third).await.expect("the third tag is queued");
    let (status, text) = submit(&maintainer_url, &bob_certificate, signed(&tag, &bob.key)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");

    // The issuer keeps a MAC of the login secret, never the secret or a stored key; neither the
    // secret nor a user name reaches the log.
    // The users document sits in the engine's state.db as plain JSON text.
    let users = compose(&["exec", "-T", "engine-1", "cat", "/data/state.db"]);
    assert!(users.contains(&alice.name), "state.db lacks the user");
    for user in [&alice, &bob] {
        assert!(!users.contains(&user.login), "a login secret in state.db");
    }
    assert!(!users.contains("\"stored_key\""), "{users}");
    let logs = compose(&["logs", "--no-color", "engine-1"]);
    for user in [&alice, &bob] {
        assert!(!logs.contains(&user.login), "a login secret in the log");
        assert!(!logs.contains(&user.name), "a user name in the engine log");
    }
}

/// The filter the held-tag test votes on: a label filter, since `pyramid` (run before by name)
/// leaves `slop` delegated to a key filters-1 does not hold, which refuses its tags.
const HELD_FILTER: &str = "useful";

/// `POST /tags` as `caller` (a visitor id); the JSON answer.
async fn tag_as(caller: &str, url: &str, action: &str, hold: Option<u64>) -> Value {
    let mut body =
        json!({ "url": url, "filter": HELD_FILTER, "action": action, "visitor": caller });
    if let Some(hold) = hold {
        body["hold_secs"] = json!(hold);
    }
    let (status, text) = post("/tags", body).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    serde_json::from_str(&text).unwrap_or(Value::Null)
}

/// The ids in `caller`'s pending groups.
async fn pending_ids(caller: &str) -> Vec<String> {
    let url = format!("{}/tags/pending?visitor={caller}", node(1).engine());
    let groups: Value = support::json(client().get(url)).await;
    groups
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["tags"].as_array().unwrap().clone())
        .map(|tag| tag["id"].as_str().unwrap().to_owned())
        .collect()
}

fn run_url(name: &str) -> (String, String) {
    let url = format!("http://blog.test:29900/{name}-{}", signing::nonce());
    let id = format!("page:{}", common::canonical_page_id(&url).unwrap());
    (url, id)
}

/// Whether filters-1's review queue holds `id` for its reports.
async fn reported(id: &str) -> bool {
    support::taggers::review()
        .await
        .iter()
        .any(|(filter, entry, reason)| filter == HELD_FILTER && entry == id && reason == "reports")
}

/// Tags sent at once with a hold (D0079): the engine sends a held tag to
/// filters-1 itself when the hold ends, an undo within the hold sends nothing, and each visitor's
/// queue is its own. Three anonymous visitors make the page reach filters-1's review queue
/// (`MYRIAD_REVIEW_AFTER_REPORTS`, 3), which is how the arrival is seen.
#[tokio::test]
#[ignore = "needs the nodes: make feature-test"]
async fn held_tags_reach_the_maintainer_after_their_hold_and_an_undo_sends_nothing() {
    let visitors: Vec<String> = (0..3)
        .map(|i| format!("held-{i}-{}", signing::nonce()))
        .collect();

    // Consent per visitor: the first tag waits unconsented; an empty submission is the consent
    // dialog's Confirm and sends it.
    for visitor in &visitors {
        let (url, _) = run_url("consent");
        let answer = tag_as(visitor, &url, "belongs", Some(15)).await;
        assert_eq!(answer["consented"], false, "{answer}");
        let groups: Value = support::json(client().get(format!(
            "{}/tags/pending?visitor={visitor}",
            node(1).engine()
        )))
        .await;
        let maintainer = groups[0]["maintainer"].as_str().unwrap().to_owned();
        let (status, text) = post(
            "/tags/submit",
            json!({ "maintainer": maintainer, "visitor": visitor }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(pending_ids(visitor).await.is_empty());
    }

    // Held: queued with a send time, not at filters-1 yet, there within a few seconds after.
    let (kept, kept_id) = run_url("held");
    for visitor in &visitors {
        let answer = tag_as(visitor, &kept, "belongs", Some(3)).await;
        assert_eq!(answer["consented"], true, "{answer}");
        assert!(answer["send_at"].is_u64(), "{answer}");
    }
    assert!(!reported(&kept_id).await, "sent before the hold ended");
    let start = std::time::Instant::now();
    while !reported(&kept_id).await {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(20),
            "the held tags never reached filters-1"
        );
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
    for visitor in &visitors {
        assert!(!pending_ids(visitor).await.contains(&kept_id));
    }

    // Undone within the hold: nothing reaches filters-1.
    let (undone, undone_id) = run_url("undone");
    for visitor in &visitors {
        tag_as(visitor, &undone, "belongs", Some(4)).await;
        tag_as(visitor, &undone, "untag", None).await;
        assert!(!pending_ids(visitor).await.contains(&undone_id));
    }
    tokio::time::sleep(std::time::Duration::from_secs(8)).await;
    assert!(
        !reported(&undone_id).await,
        "an undone tag reached filters-1"
    );

    // Each visitor sees and sends its own queue only.
    let (first, first_id) = run_url("apart");
    let (second, second_id) = run_url("apart");
    tag_as(&visitors[0], &first, "belongs", None).await;
    tag_as(&visitors[1], &second, "belongs", None).await;
    assert_eq!(pending_ids(&visitors[0]).await, vec![first_id.clone()]);
    assert_eq!(pending_ids(&visitors[1]).await, vec![second_id.clone()]);
    for (visitor, url) in [(&visitors[0], &first), (&visitors[1], &second)] {
        tag_as(visitor, url, "untag", None).await;
    }
    assert!(pending_ids(&visitors[0]).await.is_empty());
}
