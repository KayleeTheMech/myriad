use std::sync::atomic::Ordering;
use std::time::Duration;

use ed25519_dalek::SigningKey;
use serde_json::{Value, json};

use common::{Certificate, FilterSet, LocalOverride, Tag, TagDirection, Tier, signing};

use super::store::{LEGACY, MAX_ID_BYTES, MAX_TAGS, Queue, Queued};
use super::submit::{Submitted, restore, send_due, take};
use super::tags::{Pending, Tagged};
use crate::peers::unix_now;
use crate::testutil::*;

const NO_INDEX: (&str, &str) = ("MYRIAD_INDEX_URL", "http://127.0.0.1:1");
/// The browser most tests tag from, and its pending tags.
const VISITOR: &str = "visitor-aaaaaaaaaaaa";
const PENDING: &str = "/tags/pending?visitor=visitor-aaaaaaaaaaaa";

async fn tag_page(node: &Node, url: &str, filter: &str, action: &str) -> u16 {
    let body = json!({ "url": url, "filter": filter, "action": action, "visitor": VISITOR });
    node.post("/tags", body).await.status().as_u16()
}

#[tokio::test]
async fn tags_apply_at_once_are_queued_per_maintainer_and_survive_a_restart() {
    let (first, second) = (FiltersStub::start().await, FiltersStub::start().await);
    let subscriptions = [
        first.entry("transphobic", "label"),
        first.entry("slop", "block"),
        second.entry("useful", "favor"),
    ]
    .join(",");
    let dir = tempfile::tempdir().unwrap();
    let vars = [NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)];
    let node = Node::start_in(dir.path(), &vars).await;

    let subscribed: Value = node.get("/filters/subscribed").await;
    let (first_key, second_key) = (
        signing::encode_key(&first.key.verifying_key()),
        signing::encode_key(&second.key.verifying_key()),
    );
    assert_eq!(
        subscribed,
        json!([
            { "filter":"transphobic", "host_filter": "transphobic", "use": "label", "maintainer": first.url, "url": format!("{}/filters/transphobic", first.url), "host_key": first_key, "source": "config" },
            { "filter":"slop", "host_filter": "slop", "use": "block", "maintainer": first.url, "url": format!("{}/filters/slop", first.url), "host_key": first_key, "source": "config" },
            { "filter":"useful", "host_filter": "useful", "use": "label", "maintainer": second.url, "url": format!("{}/filters/useful", second.url), "host_key": second_key, "default_role": "favor", "source": "config" },
        ])
    );

    let page = "https://news.test/1?utm_source=x#top";
    assert_eq!(tag_page(&node, page, "transphobic", "belongs").await, 200);
    assert_eq!(
        tag_page(&node, page, "transphobic", "does_not_belong").await,
        200
    );
    assert_eq!(
        tag_page(&node, "http://blog.test/2", "useful", "belongs").await,
        200
    );
    assert_eq!(
        tag_page(&node, "http://blog.test/3", "slop", "belongs").await,
        200
    );
    let set: FilterSet = node.get("/filters").await;
    assert_eq!(
        serde_json::to_value(&set.overrides).unwrap(),
        json!([
            { "filter":"transphobic", "id": "page:news.test/1", "direction": "does_not_belong" },
            { "filter":"useful", "id": "page:blog.test/2", "direction": "belongs" },
            { "filter":"slop", "id": "page:blog.test/3", "direction": "belongs" },
        ])
    );
    let day = common::today();
    let pending: Value = node.get(PENDING).await;
    let expected = json!([
        {
            "maintainer": first.url,
            "consented": false,
            "tags": [
                { "id": "page:news.test/1", "filter":"transphobic", "direction": "does_not_belong", "day": day },
                { "id": "page:blog.test/3", "filter":"slop", "direction": "belongs", "day": day },
            ]
        },
        {
            "maintainer": second.url,
            "consented": false,
            "tags": [{ "id": "page:blog.test/2", "filter":"useful", "direction": "belongs", "day": day }]
        },
    ]);
    assert_eq!(pending, expected);

    // Untag drops the override and the queued tag.
    assert_eq!(
        tag_page(&node, "http://blog.test/3", "slop", "untag").await,
        200
    );
    let set: FilterSet = node.get("/filters").await;
    assert_eq!(set.overrides.len(), 2);
    let pending: Value = node.get(PENDING).await;
    assert_eq!(pending[0]["tags"].as_array().unwrap().len(), 1);

    for (url, filter, action) in [
        ("http://news.test/1", "unknown", "belongs"),
        ("not a url", "slop", "belongs"),
    ] {
        assert_eq!(
            tag_page(&node, url, filter, action).await,
            400,
            "{url} {filter}"
        );
    }
    assert!(tag_page(&node, "http://news.test/1", "slop", "maybe").await >= 400);
    assert_eq!(
        node.post("/allowlist", json!({ "url": "http://b.test/1" }))
            .await
            .status(),
        204
    );
    node.stop().await;

    let restarted = Node::start_in(dir.path(), &vars).await;
    let kept: FilterSet = restarted.get("/filters").await;
    assert_eq!(kept.overrides, set.overrides);
    let kept: Value = restarted.get(PENDING).await;
    assert_eq!(kept, pending);
    assert!(
        restarted
            .engine
            .local
            .lock()
            .unwrap()
            .allowlist
            .contains("page:b.test/1")
    );
}

#[tokio::test]
async fn submission_without_a_certificate_sends_every_queued_tag_anonymous_and_records_consent() {
    let host = FiltersStub::start().await;
    host.publish("transphobic", Tier::Label, 1, &[]);
    let subscriptions = host.entry("transphobic", "label");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let submit = || async {
        let response = node
            .post(
                "/tags/submit",
                json!({ "maintainer": host.url, "visitor": VISITOR }),
            )
            .await;
        assert_eq!(response.status(), 200);
        response.json::<Submitted>().await.unwrap()
    };
    let pending = || async { node.get::<Value>(PENDING).await };

    tag_page(&node, "http://news.test/1", "transphobic", "belongs").await;
    tag_page(
        &node,
        "http://news.test/2",
        "transphobic",
        "does_not_belong",
    )
    .await;
    assert_eq!(
        submit().await,
        Submitted {
            accepted: 2,
            rejected: 0
        }
    );
    assert_eq!(pending().await, json!([]));
    // Without a certificate the tags are anonymous: D0007's fields and nothing else.
    let sent = host.tags.lock().unwrap().clone();
    assert_eq!(
        serde_json::to_value(&sent[0]).unwrap(),
        json!({ "id": "page:news.test/1", "filter":"transphobic", "direction": "belongs", "day": common::today() })
    );
    // Forwarded under the node's key, as the filters service requires (D0068).
    let forwarders = host.forwarded_by.lock().unwrap().clone();
    assert_eq!(forwarders, vec![node.engine.public_key.clone(); 2]);
    tag_page(&node, "http://news.test/3", "transphobic", "belongs").await;
    assert_eq!(pending().await[0]["consented"], true);
    assert_eq!(submit().await.accepted, 1);

    // Refused tags leave the queue; over the maintainer's rate limit they stay.
    host.tag_status.store(400, Ordering::SeqCst);
    tag_page(&node, "http://news.test/4", "transphobic", "belongs").await;
    assert_eq!(
        submit().await,
        Submitted {
            accepted: 0,
            rejected: 1
        }
    );
    host.tag_status.store(429, Ordering::SeqCst);
    tag_page(&node, "http://news.test/5", "transphobic", "belongs").await;
    assert_eq!(submit().await, Submitted::default());
    assert_eq!(pending().await[0]["tags"].as_array().unwrap().len(), 1);
    // A filters service on another protocol major leaves the tag queued too.
    host.tag_status.store(426, Ordering::SeqCst);
    assert_eq!(submit().await, Submitted::default());
    assert_eq!(pending().await[0]["tags"].as_array().unwrap().len(), 1);

    let response = node
        .post(
            "/tags/submit",
            json!({ "maintainer": "http://other.test:29175", "visitor": VISITOR }),
        )
        .await;
    assert_eq!(response.status(), 404);
}

#[tokio::test]
async fn anonymous_tags_carry_the_submit_day_not_the_tagging_day() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("transphobic", "label");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    tag_page(&node, "http://news.test/1", "transphobic", "belongs").await;
    // Tagged a week ago and kept in the queue since.
    let today = common::today();
    let key = format!("visitor:{VISITOR}");
    node.engine
        .local
        .lock()
        .unwrap()
        .queues
        .get_mut(&key)
        .unwrap()
        .tags[0]
        .tag
        .day = today - 7;

    let pending: Value = node.get(PENDING).await;
    assert_eq!(pending[0]["tags"][0]["day"], today);
    let response = node
        .post(
            "/tags/submit",
            json!({ "maintainer": host.url, "visitor": VISITOR }),
        )
        .await;
    assert_eq!(response.json::<Submitted>().await.unwrap().accepted, 1);
    let sent = host.tags.lock().unwrap()[0].clone();
    assert_eq!(sent.day, today);
    assert!(
        node.engine.local.lock().unwrap().queues[&key]
            .tags
            .is_empty()
    );
}

#[tokio::test]
async fn the_one_queue_of_before_is_sent_anonymously_by_the_next_due_round_and_then_gone() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let dir = tempfile::tempdir().unwrap();
    // As written before queues per caller, with node tagger certificates from before D0076.
    let certificate = signing::certify(&random_key(), "tagger", 20_000);
    let old = |n: u32| json!({ "id": format!("page:old.test/{n}"), "filter":"slop", "direction": "belongs", "day": 20_000 });
    let file = json!({
        "overrides": [], "queue": [old(1), old(2)], "consented": [host.url],
        "certificates": [certificate],
    });
    std::fs::write(dir.path().join("local.json"), file.to_string()).unwrap();
    let vars = [NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)];
    let node = Node::start_in(dir.path(), &vars).await;

    node_with_user(&node, "alice").await;
    // No caller's pending tags hold them any more.
    let pending: Vec<Pending> = node.get("/tags/pending?user=alice").await;
    assert!(pending.is_empty());
    assert!(host.tags.lock().unwrap().is_empty());

    // The next due round sends them anonymously, never signed, and the queue is gone.
    send_due(&node.engine).await;
    let sent = host.tags.lock().unwrap().clone();
    let ids: Vec<&str> = sent.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["page:old.test/1", "page:old.test/2"]);
    assert!(
        sent.iter()
            .all(|t| t.certificate.is_none() && t.signature.is_none())
    );
    assert!(sent.iter().all(|t| t.day == common::today()));
    assert!(
        !node
            .engine
            .local
            .lock()
            .unwrap()
            .queues
            .contains_key(LEGACY)
    );
    send_due(&node.engine).await;
    assert_eq!(host.tags.lock().unwrap().len(), 2, "sent once");
    node.stop().await;

    let restarted = Node::start_in(dir.path(), &vars).await;
    let local = restarted.engine.local.lock().unwrap();
    assert!(!local.queues.contains_key(LEGACY));
}

/// `POST /tags` as user `user`.
async fn tag_as(node: &Node, user: &str, url: &str, action: &str) -> u16 {
    let body = json!({ "url": url, "filter":"slop", "action": action, "user": user });
    node.post("/tags", body).await.status().as_u16()
}

/// Registers `user` at `node`: the browser key, the user name and the certificate.
async fn node_with_user(node: &Node, user: &str) -> (SigningKey, String, Certificate) {
    let (key, certificate) = register_user(node, user, &login_secret()).await;
    (key, user.to_owned(), certificate)
}

/// A tag the browser signs at once, held for `hold_secs`, from `caller` (`user` or
/// `visitor` and its value).
async fn held_tag(
    node: &Node,
    caller: (&str, &str),
    signer: Option<(&SigningKey, &Certificate)>,
    n: u32,
    hold_secs: u64,
) -> Tagged {
    let mut body = json!({
        "url": format!("http://news.test/{n}"), "filter":"slop", "action": "belongs",
        "hold_secs": hold_secs,
    });
    body[caller.0] = json!(caller.1);
    if let Some((key, certificate)) = signer {
        let id = format!("page:news.test/{n}");
        let tag = browser_signed(key, &id, "slop", TagDirection::Belongs, common::today());
        body["day"] = json!(tag.day);
        body["signature"] = json!(tag.signature);
        body["certificate"] = json!(certificate);
    }
    let response = node.post("/tags", body).await;
    assert_eq!(response.status(), 200);
    response.json().await.unwrap()
}

/// Records the caller's consent for `host` by an empty submission.
async fn consent(node: &Node, host: &FiltersStub, caller: (&str, &str)) {
    let mut body = json!({ "maintainer": host.url });
    body[caller.0] = json!(caller.1);
    assert_eq!(node.post("/tags/submit", body).await.status(), 200);
}

#[tokio::test]
async fn a_held_tag_is_sent_by_the_engine_when_its_hold_ends() {
    let host = FiltersStub::start().await;
    let (node, alice, certificate) = node_with_alice(&host).await;
    let caller = ("user", "alice");
    consent(&node, &host, caller).await;

    let before = unix_now();
    let tagged = held_tag(&node, caller, Some((&alice, &certificate)), 1, 2).await;
    assert!(tagged.consented);
    let send_at = tagged.send_at.expect("held");
    assert!((before + 2..=unix_now() + 2).contains(&send_at));
    // Anonymous visitors are held alike.
    let visitor = ("visitor", VISITOR);
    consent(&node, &host, visitor).await;
    assert!(held_tag(&node, visitor, None, 2, 2).await.send_at.is_some());

    send_due(&node.engine).await;
    assert!(host.tags.lock().unwrap().is_empty(), "still held");
    let pending: Vec<Pending> = node.get("/tags/pending?user=alice").await;
    assert_eq!(pending[0].tags[0].send_at, Some(send_at));

    tokio::time::sleep(Duration::from_millis(2100)).await;
    send_due(&node.engine).await;
    let sent = host.tags.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    let signed = sent.iter().find(|t| t.id == "page:news.test/1").unwrap();
    assert_eq!(signed.certificate.as_ref(), Some(&certificate));
    assert!(signing::verify_tag(signed));
    let anonymous = sent.iter().find(|t| t.id == "page:news.test/2").unwrap();
    assert!(anonymous.certificate.is_none());
    let pending: Vec<Pending> = node.get("/tags/pending?user=alice").await;
    assert!(pending.is_empty());

    // A counter-vote, hold 0, goes with the next round.
    let mut body = json!({
        "url": "http://news.test/1", "filter":"slop", "action": "does_not_belong",
        "user": "alice", "hold_secs": 0,
    });
    let counter = browser_signed(
        &alice,
        "page:news.test/1",
        "slop",
        TagDirection::DoesNotBelong,
        common::today(),
    );
    body["day"] = json!(counter.day);
    body["signature"] = json!(counter.signature);
    body["certificate"] = json!(certificate);
    assert_eq!(node.post("/tags", body).await.status(), 200);
    send_due(&node.engine).await;
    let last = host.tags.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.direction, TagDirection::DoesNotBelong);
}

#[tokio::test]
async fn an_undo_within_the_hold_sends_nothing_and_without_consent_the_tag_waits() {
    let host = FiltersStub::start().await;
    let (node, alice, certificate) = node_with_alice(&host).await;
    let caller = ("user", "alice");
    // No consent yet: the hold is not taken, the tag waits for the consent and a submission.
    let tagged = held_tag(&node, caller, Some((&alice, &certificate)), 1, 0).await;
    assert!(!tagged.consented && tagged.send_at.is_none());
    send_due(&node.engine).await;
    assert!(host.tags.lock().unwrap().is_empty());

    consent(&node, &host, caller).await;
    assert_eq!(
        host.tags.lock().unwrap().len(),
        1,
        "the consent's submission sent it"
    );
    let tagged = held_tag(&node, caller, Some((&alice, &certificate)), 2, 1).await;
    assert!(tagged.send_at.is_some());
    assert_eq!(
        tag_as(&node, "alice", "http://news.test/2", "untag").await,
        200
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    send_due(&node.engine).await;
    assert_eq!(host.tags.lock().unwrap().len(), 1, "undone within the hold");
    let set: FilterSet = node.get("/filters").await;
    assert!(set.overrides.iter().all(|o| o.id != "page:news.test/2"));
}

#[tokio::test]
async fn two_users_queues_stay_apart() {
    let host = FiltersStub::start().await;
    let (node, alice, alice_certificate) = node_with_alice(&host).await;
    let (bob, _, bob_certificate) = node_with_user(&node, "bob").await;
    tag_as(&node, "alice", "http://news.test/1", "belongs").await;
    tag_as(&node, "bob", "http://news.test/2", "belongs").await;
    tag_page(&node, "http://news.test/3", "slop", "belongs").await;

    let ids = async |path: &str| {
        let pending: Vec<Pending> = node.get(path).await;
        let tags = pending.iter().flat_map(|p| p.tags.iter());
        tags.map(|q| q.tag.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(ids("/tags/pending?user=alice").await, ["page:news.test/1"]);
    assert_eq!(ids("/tags/pending?user=bob").await, ["page:news.test/2"]);
    assert_eq!(ids(PENDING).await, ["page:news.test/3"]);

    // Alice cannot sign Bob's tag: it is not in her queue.
    let today = common::today();
    let bobs = browser_signed(
        &alice,
        "page:news.test/2",
        "slop",
        TagDirection::Belongs,
        today,
    );
    let body = json!({
        "maintainer": host.url, "user": "alice", "certificate": alice_certificate,
        "signed": [bobs],
    });
    assert_eq!(node.post("/tags/submit", body).await.status(), 400);
    // Nor submit as Bob with her certificate, nor queue a tag in his name with it.
    let mine = browser_signed(
        &alice,
        "page:news.test/1",
        "slop",
        TagDirection::Belongs,
        today,
    );
    let body = json!({
        "maintainer": host.url, "user": "bob", "certificate": alice_certificate,
        "signed": [mine],
    });
    assert_eq!(node.post("/tags/submit", body).await.status(), 403);
    let mut body = json!({
        "url": "http://news.test/4", "filter":"slop", "action": "belongs", "user": "bob",
        "hold_secs": 15,
    });
    let fourth = browser_signed(
        &alice,
        "page:news.test/4",
        "slop",
        TagDirection::Belongs,
        today,
    );
    body["day"] = json!(fourth.day);
    body["signature"] = json!(fourth.signature);
    body["certificate"] = json!(alice_certificate);
    assert_eq!(node.post("/tags", body).await.status(), 403);

    // Bob's anonymous submission sends his tag only.
    let body = json!({ "maintainer": host.url, "user": "bob" });
    let submitted: Submitted = node.post("/tags/submit", body).await.json().await.unwrap();
    assert_eq!(submitted.accepted, 1);
    let sent = host.tags.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].id, "page:news.test/2");
    assert_eq!(ids("/tags/pending?user=alice").await, ["page:news.test/1"]);
    assert_eq!(ids(PENDING).await, ["page:news.test/3"]);
    let _ = bob_certificate;
    let _ = bob;

    // Unknown users and malformed visitor ids are refused.
    for path in [
        "/tags/pending?user=eve",
        "/tags/pending?visitor=short",
        "/tags/pending",
    ] {
        let response = reqwest::get(format!("{}{path}", node.user)).await.unwrap();
        assert_eq!(response.status(), 400, "{path}");
    }
}

#[tokio::test]
async fn a_queue_grows_to_a_hundred_tags_and_no_further() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    for n in 0..MAX_TAGS {
        let url = format!("http://news.test/{n}");
        assert_eq!(tag_page(&node, &url, "slop", "belongs").await, 200);
    }
    assert_eq!(
        tag_page(&node, "http://news.test/x", "slop", "belongs").await,
        409
    );
    // Replacing a queued tag does not grow the queue; another caller has a queue of their own.
    let replaced = tag_page(&node, "http://news.test/0", "slop", "does_not_belong").await;
    assert_eq!(replaced, 200);
    let body = json!({ "url": "http://news.test/x", "filter":"slop", "action": "belongs",
        "visitor": "visitor-bbbbbbbbbbbb" });
    assert_eq!(node.post("/tags", body).await.status(), 200);
}

/// A node subscribed to `slop` at `host`, with `alice` registered: her browser key and
/// certificate.
async fn node_with_alice(host: &FiltersStub) -> (Node, SigningKey, Certificate) {
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let (key, certificate) = register_user(&node, "alice", &login_secret()).await;
    (node, key, certificate)
}

async fn submit_signed(
    node: &Node,
    host: &FiltersStub,
    certificate: &Certificate,
    signed: &[Tag],
) -> reqwest::Response {
    let body = json!({ "maintainer": host.url, "certificate": certificate, "signed": signed, "visitor": VISITOR });
    node.post("/tags/submit", body).await
}

#[tokio::test]
async fn a_pre_signed_tag_is_verified_and_forwarded_unchanged() {
    let host = FiltersStub::start().await;
    let subscriptions = [host.entry("slop", "block"), host.entry("useful", "favor")];
    let subscriptions = subscriptions.join(",");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let (key, certificate) = register_user(&node, "alice", &login_secret()).await;
    tag_page(&node, "http://news.test/1", "slop", "belongs").await;
    tag_page(&node, "http://news.test/2", "useful", "does_not_belong").await;
    tag_page(&node, "http://news.test/3", "slop", "belongs").await;

    // A certificate without signed tags sends nothing.
    let response = submit_signed(&node, &host, &certificate, &[]).await;
    let submitted: Submitted = response.json().await.unwrap();
    assert_eq!(submitted, Submitted::default());
    assert!(host.tags.lock().unwrap().is_empty());

    let today = common::today();
    let signed = [
        browser_signed(
            &key,
            "page:news.test/1",
            "slop",
            TagDirection::Belongs,
            today,
        ),
        browser_signed(
            &key,
            "page:news.test/2",
            "useful",
            TagDirection::DoesNotBelong,
            today - 1,
        ),
    ];
    let response = submit_signed(&node, &host, &certificate, &signed).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Submitted>().await.unwrap(),
        Submitted {
            accepted: 2,
            rejected: 0
        }
    );
    let sent = host.tags.lock().unwrap().clone();
    let expected: Vec<Tag> = signed
        .into_iter()
        .map(|tag| Tag {
            certificate: Some(certificate.clone()),
            ..tag
        })
        .collect();
    assert_eq!(sent, expected);
    assert!(sent.iter().all(signing::verify_tag));

    // The unsigned tag stays queued.
    let pending: Value = node.get(PENDING).await;
    assert_eq!(pending[0]["consented"], true);
    assert_eq!(
        pending[0]["tags"],
        json!([{ "id": "page:news.test/3", "filter":"slop", "direction": "belongs", "day": today }])
    );
}

#[tokio::test]
async fn a_tag_with_a_bad_signature_is_refused_and_nothing_is_sent() {
    let host = FiltersStub::start().await;
    let (node, key, certificate) = node_with_alice(&host).await;
    tag_page(&node, "http://news.test/1", "slop", "belongs").await;
    tag_page(&node, "http://news.test/2", "slop", "belongs").await;
    let today = common::today();
    let (first, second) = ("page:news.test/1", "page:news.test/2");
    let good = browser_signed(&key, first, "slop", TagDirection::Belongs, today);
    let cases = [
        (
            "signed by another key",
            vec![browser_signed(
                &random_key(),
                first,
                "slop",
                TagDirection::Belongs,
                today,
            )],
        ),
        (
            "day changed after signing",
            vec![Tag {
                day: today - 1,
                ..good.clone()
            }],
        ),
        (
            "other direction than queued",
            vec![browser_signed(
                &key,
                first,
                "slop",
                TagDirection::DoesNotBelong,
                today,
            )],
        ),
        (
            "not queued",
            vec![browser_signed(
                &key,
                "page:news.test/9",
                "slop",
                TagDirection::Belongs,
                today,
            )],
        ),
        (
            "two days old",
            vec![browser_signed(
                &key,
                first,
                "slop",
                TagDirection::Belongs,
                today - 2,
            )],
        ),
        (
            "tomorrow",
            vec![browser_signed(
                &key,
                first,
                "slop",
                TagDirection::Belongs,
                today + 1,
            )],
        ),
        (
            "no signature",
            vec![Tag {
                signature: None,
                ..good.clone()
            }],
        ),
        ("signed twice", vec![good.clone(), good.clone()]),
        (
            "certificate inside the tag",
            vec![Tag {
                certificate: Some(certificate.clone()),
                ..good.clone()
            }],
        ),
        (
            "a bad one beside a good one",
            vec![
                good.clone(),
                browser_signed(&random_key(), second, "slop", TagDirection::Belongs, today),
            ],
        ),
    ];
    for (case, signed) in cases {
        let response = submit_signed(&node, &host, &certificate, &signed).await;
        assert_eq!(response.status(), 400, "{case}");
    }
    for body in [
        json!({ "maintainer": host.url, "signed": [good], "visitor": VISITOR }),
        json!({ "maintainer": host.url, "certificate": certificate, "signed": "x", "visitor": VISITOR }),
        json!({ "maintainer": host.url, "certificate": "x", "visitor": VISITOR }),
        json!({ "maintainer": host.url, "certificate": certificate, "signed": [good] }),
    ] {
        let response = node.post("/tags/submit", body.clone()).await;
        assert_eq!(response.status(), 400, "{body}");
    }
    assert!(host.tags.lock().unwrap().is_empty());
    let pending: Value = node.get(PENDING).await;
    assert_eq!(pending[0]["tags"].as_array().unwrap().len(), 2);
    assert_eq!(pending[0]["consented"], false, "a refusal records nothing");
}

#[tokio::test]
async fn a_tag_with_another_users_certificate_is_refused() {
    let host = FiltersStub::start().await;
    let (node, alice, _) = node_with_alice(&host).await;
    let (_, bob) = register_user(&node, "bob", &login_secret()).await;
    tag_page(&node, "http://news.test/1", "slop", "belongs").await;
    let today = common::today();
    let signed = [browser_signed(
        &alice,
        "page:news.test/1",
        "slop",
        TagDirection::Belongs,
        today,
    )];
    // Bob's certificate is active, but Alice's key signed the tag.
    let response = submit_signed(&node, &host, &bob, &signed).await;
    assert_eq!(response.status(), 400);
    // Keys certified by this node, but not as any user's active certificate.
    let alice_key = signing::encode_key(&alice.verifying_key());
    for certificate in [
        signing::certify(&node.engine.key, &bob.tagger_key, today - 1),
        signing::certify(&node.engine.key, &alice_key, today - 1),
    ] {
        let response = submit_signed(&node, &host, &certificate, &signed).await;
        assert_eq!(response.status(), 403);
    }
    assert!(host.tags.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_submission_sends_at_most_a_hundred_tags() {
    let host = FiltersStub::start().await;
    let (node, key, certificate) = node_with_alice(&host).await;
    let today = common::today();
    let mut signed = Vec::new();
    for n in 0..=MAX_TAGS {
        let url = format!("http://news.test/{n}");
        if n < MAX_TAGS {
            assert_eq!(tag_page(&node, &url, "slop", "belongs").await, 200);
        }
        let id = format!("page:news.test/{n}");
        signed.push(browser_signed(
            &key,
            &id,
            "slop",
            TagDirection::Belongs,
            today,
        ));
    }
    let response = submit_signed(&node, &host, &certificate, &signed).await;
    assert_eq!(response.status(), 413);
    assert!(host.tags.lock().unwrap().is_empty());
    let pending: Value = node.get(PENDING).await;
    assert_eq!(pending[0]["consented"], false, "a refusal records nothing");

    let response = submit_signed(&node, &host, &certificate, &signed[..100]).await;
    assert_eq!(response.json::<Submitted>().await.unwrap().accepted, 100);

    // Anonymous: a full queue goes in one submission.
    for n in 200..200 + MAX_TAGS {
        let url = format!("http://news.test/{n}");
        assert_eq!(tag_page(&node, &url, "slop", "belongs").await, 200);
    }
    let anonymous = || {
        let body = json!({ "maintainer": host.url, "visitor": VISITOR });
        node.post("/tags/submit", body)
    };
    let submitted: Submitted = anonymous().await.json().await.unwrap();
    assert_eq!(submitted.accepted, 100);
    let pending: Vec<Pending> = node.get(PENDING).await;
    assert!(pending.is_empty());
    assert_eq!(host.tags.lock().unwrap().len(), 200);
}

#[tokio::test]
async fn a_certificate_of_another_issuer_is_refused() {
    let host = FiltersStub::start().await;
    let (node, key, certificate) = node_with_alice(&host).await;
    tag_page(&node, "http://news.test/1", "slop", "belongs").await;
    let today = common::today();
    let signed = [browser_signed(
        &key,
        "page:news.test/1",
        "slop",
        TagDirection::Belongs,
        today,
    )];
    let elsewhere = signing::certify(&random_key(), &certificate.tagger_key, today);
    let mut relabelled = elsewhere.clone();
    relabelled.issuer_key = node.engine.public_key.clone();
    let mut redated = certificate.clone();
    redated.day -= 1;
    for (case, other) in [
        ("another issuer", elsewhere),
        ("relabelled to this node", relabelled),
        ("changed after issue", redated),
    ] {
        let response = submit_signed(&node, &host, &other, &signed).await;
        assert_eq!(response.status(), 403, "{case}");
    }
    assert!(host.tags.lock().unwrap().is_empty());
    // The same tags under the user's own certificate go.
    let response = submit_signed(&node, &host, &certificate, &signed).await;
    assert_eq!(response.json::<Submitted>().await.unwrap().accepted, 1);
}

#[tokio::test]
async fn two_hosts_filters_of_one_name_stand_side_by_side() {
    let (first, second) = (FiltersStub::start().await, FiltersStub::start().await);
    first.publish("transphobic", Tier::Label, 1, &["page:a.test/1"]);
    second.publish("transphobic", Tier::Label, 7, &["page:b.test/1"]);
    let subscriptions = [
        first.entry("transphobic", "label"),
        second.entry("transphobic", "label"),
    ]
    .join(",");
    let index = IndexStub::start(vec![page("a.test", 1), page("b.test", 1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
    ])
    .await;
    node.poll().await;
    let second_key = signing::encode_key(&second.key.verifying_key());
    let local = format!("transphobic@{}", &second_key[..8]);

    // Each with its own release under its own name.
    let set: FilterSet = node.get("/filters").await;
    let held: Vec<(&str, u64)> = set
        .releases
        .iter()
        .map(|r| (r.name(), r.manifest.version))
        .collect();
    assert_eq!(held, [("transphobic", 1), (local.as_str(), 7)]);
    assert_eq!(set.releases[1].manifest.filter, "transphobic");
    for name in ["transphobic", local.as_str()] {
        let url = format!("{}/filters/{name}/bloom", node.user);
        assert_eq!(reqwest::get(url).await.unwrap().status(), 200, "{name}");
    }
    let subscribed: Value = node.get("/filters/subscribed").await;
    assert_eq!(subscribed[1]["filter"], local.as_str());
    assert_eq!(subscribed[1]["host_filter"], "transphobic");
    assert_eq!(subscribed[1]["host_key"], second_key.as_str());

    // Badges by local name.
    let response = node.search("q=x").await;
    let badges: Vec<(&str, Vec<String>)> = response
        .results
        .iter()
        .map(|r| (r.url.as_str(), r.labels.clone()))
        .collect();
    assert_eq!(
        badges,
        [
            ("http://a.test/1", vec!["transphobic".to_owned()]),
            ("http://b.test/1", vec![local.clone()]),
        ]
    );

    // A signed tag on the second goes to its host under the host's name.
    let (key, certificate) = register_user(&node, "alice", &login_secret()).await;
    consent(&node, &second, ("user", "alice")).await;
    let signed = browser_signed(
        &key,
        "page:c.test/1",
        "transphobic",
        TagDirection::Belongs,
        common::today(),
    );
    let body = json!({
        "url": "http://c.test/1", "filter":local, "action": "belongs", "user": "alice",
        "day": signed.day, "signature": signed.signature, "certificate": certificate,
        "hold_secs": 0,
    });
    assert_eq!(node.post("/tags", body).await.status(), 200);
    send_due(&node.engine).await;
    let sent = second.tags.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].filter, "transphobic");
    assert!(signing::verify_tag(&sent[0]));
    assert!(first.tags.lock().unwrap().is_empty());
    // The override is the local filter's.
    let set: FilterSet = node.get("/filters").await;
    assert_eq!(set.overrides[0].filter, local);

    // An anonymous tag on it goes there too, under the host's name.
    tag_page(&node, "http://c.test/2", &local, "belongs").await;
    let body = json!({ "maintainer": second.url, "visitor": VISITOR });
    let submitted: Submitted = node.post("/tags/submit", body).await.json().await.unwrap();
    assert_eq!(submitted.accepted, 1);
    assert_eq!(second.tags.lock().unwrap()[1].filter, "transphobic");

    // The same URL twice is still refused.
    let twice = [
        first.entry("transphobic", "label"),
        first.entry("transphobic", "label"),
    ];
    let err = common::subscription::parse_subscriptions(&twice.join(",")).unwrap_err();
    assert!(err.contains("twice"), "{err}");
}

#[tokio::test]
async fn queues_overrides_and_page_ids_are_bounded() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let long = format!("http://news.test/{}", "a".repeat(MAX_ID_BYTES));
    assert_eq!(tag_page(&node, &long, "slop", "belongs").await, 400);
    let allow = node.post("/allowlist", json!({ "url": long })).await;
    assert_eq!(allow.status(), 400);

    // Full of queues: a new caller's queue takes the place of the oldest visitor queue
    // without a consent, before any with one.
    let (max_queues, max_overrides) = (
        node.engine.config.max_visitor_queues,
        node.engine.config.max_overrides,
    );
    {
        let mut local = node.engine.local.lock().unwrap();
        for n in 0..max_queues {
            let mut queue = Queue {
                last_used: n as u64 + 10,
                ..Queue::default()
            };
            if n < 3 {
                queue.consented.insert(host.url.clone());
            }
            local.queues.insert(format!("visitor:{n:020}"), queue);
        }
    }
    assert_eq!(
        tag_page(&node, "http://news.test/1", "slop", "belongs").await,
        200
    );
    {
        let local = node.engine.local.lock().unwrap();
        assert_eq!(local.queues.len(), max_queues);
        assert!(local.queues.contains_key(&format!("visitor:{VISITOR}")));
        assert!(
            local.queues.contains_key(&format!("visitor:{:020}", 0)),
            "consented"
        );
        assert!(
            !local.queues.contains_key(&format!("visitor:{:020}", 3)),
            "oldest"
        );
    }

    // Full of overrides, all users' but the visitor's `news.test/1`: a new page takes the
    // place of that visitor override.
    {
        let mut local = node.engine.local.lock().unwrap();
        for n in local.overrides.len()..max_overrides {
            local.overrides.push(LocalOverride {
                filter: "slop".into(),
                id: format!("page:filler.test/{n}"),
                direction: TagDirection::Belongs,
            });
        }
    }
    let user_tag = |n: u32| {
        json!({ "url": format!("http://news.test/{n}"), "filter":"slop", "action": "belongs",
            "user": "alice" })
    };
    register_user(&node, "alice", &login_secret()).await;
    assert_eq!(node.post("/tags", user_tag(2)).await.status(), 200);
    {
        let local = node.engine.local.lock().unwrap();
        assert_eq!(local.overrides.len(), max_overrides);
        assert!(local.overrides.iter().all(|o| o.id != "page:news.test/1"));
        assert!(
            local.visitor_overrides.is_empty(),
            "the user's own is not a visitor's"
        );
    }
    // Only users' overrides left: a new page is refused, a page already tagged may change.
    assert_eq!(node.post("/tags", user_tag(3)).await.status(), 409);
    assert_eq!(
        tag_page(&node, "http://news.test/4", "slop", "belongs").await,
        409
    );
    let again = tag_page(&node, "http://news.test/2", "slop", "does_not_belong").await;
    assert_eq!(again, 200);
}

#[tokio::test]
async fn a_full_allowlist_drops_its_oldest_page_for_a_new_one() {
    let node = Node::start(&[NO_INDEX, ("MYRIAD_MAX_ALLOWLIST", "3")]).await;
    for n in 1..=5 {
        let allowed = json!({ "url": format!("http://allowed.test/{n}") });
        assert_eq!(node.post("/allowlist", allowed).await.status(), 204);
    }
    let local = node.engine.local.lock().unwrap();
    let kept: Vec<&str> = local.allowlist.iter().map(String::as_str).collect();
    assert_eq!(
        kept,
        [
            "page:allowed.test/3",
            "page:allowed.test/4",
            "page:allowed.test/5"
        ]
    );
    assert_eq!(local.allowlist_order.len(), 3);
}

#[tokio::test]
async fn queued_tags_are_capped_over_all_visitors_and_never_take_a_users_queue() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[
        NO_INDEX,
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_MAX_QUEUED_TAGS", "5"),
        ("MYRIAD_MAX_VISITOR_QUEUES", "3"),
    ])
    .await;
    node.engine.local.lock().unwrap().queues.insert(
        "user:alice".into(),
        Queue {
            tags: vec![queued("slop", "page:u.test/1"); 4],
            ..Queue::default()
        },
    );
    let tag_as = |visitor: &'static str, n: u32| {
        let node = &node;
        async move {
            let url = format!("http://news.test/{visitor}/{n}");
            let body = json!({ "url": url, "filter":"slop", "action": "belongs",
                "visitor": format!("visitor-{visitor}-aaaaaaaa") });
            node.post("/tags", body).await.status().as_u16()
        }
    };
    for n in 0..3 {
        assert_eq!(tag_as("one", n).await, 200);
    }
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    for n in 0..3 {
        assert_eq!(tag_as("two", n).await, 200);
    }
    // 6 queued tags beyond 5: the older visitor's queue went, the newer one stays.
    {
        let local = node.engine.local.lock().unwrap();
        assert!(!local.queues.contains_key("visitor:visitor-one-aaaaaaaa"));
        assert_eq!(local.queues["visitor:visitor-two-aaaaaaaa"].tags.len(), 3);
        assert_eq!(local.queues["user:alice"].tags.len(), 4);
    }
    // More queues than allowed: the longest unused goes.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    for visitor in ["three", "four", "five"] {
        assert_eq!(tag_as(visitor, 0).await, 200);
        tokio::time::sleep(Duration::from_millis(1_100)).await;
    }
    let local = node.engine.local.lock().unwrap();
    let visitors = local
        .queues
        .keys()
        .filter(|k| k.starts_with("visitor:"))
        .count();
    assert_eq!(visitors, 3);
    assert!(!local.queues.contains_key("visitor:visitor-two-aaaaaaaa"));
    assert!(local.queues.contains_key("user:alice"));
}

fn queued(filter: &str, id: &str) -> Queued {
    Queued {
        tag: Tag {
            id: id.into(),
            filter: filter.into(),
            direction: TagDirection::Belongs,
            day: 1,
            certificate: None,
            signature: None,
        },
        send_at: None,
        url: None,
        key: None,
    }
}

#[test]
fn local_json_at_the_default_caps_is_a_few_megabytes() {
    let config = crate::config::Config::from_vars(|_| None).unwrap();
    let size = |id: &dyn Fn(usize) -> String| {
        let mut local = super::Local::default();
        for n in 0..config.max_overrides {
            let (filter, id) = ("a-filter-name".to_owned(), id(n));
            local.visitor_overrides.insert((filter.clone(), id.clone()));
            local.overrides.push(LocalOverride {
                filter,
                id,
                direction: TagDirection::Belongs,
            });
        }
        for n in 0..config.max_allowlist {
            let id = id(n);
            local.allowlist_order.push_back(id.clone());
            local.allowlist.insert(id);
        }
        let per_queue = config.max_queued_tags / config.max_visitor_queues;
        for q in 0..config.max_visitor_queues {
            let tags = (0..per_queue)
                .map(|n| {
                    let mut tag = queued("a-filter-name", &id(q * per_queue + n));
                    tag.url =
                        Some("http://engine-1.example.org:29175/filters/a-filter-name".into());
                    tag.key = Some("A".repeat(43));
                    tag
                })
                .collect();
            let queue = Queue {
                tags,
                consented: ["http://engine-1.example.org:29175".to_owned()].into(),
                last_used: 1_800_000_000,
            };
            local.queues.insert(format!("visitor:{q:064}"), queue);
        }
        serde_json::to_vec(&local).unwrap().len()
    };
    let short = size(&|n| format!("page:news.example.org/articles/{n}"));
    let long = size(&|n| format!("page:{n:0>width$}", width = MAX_ID_BYTES - 5));
    eprintln!("local.json at the caps: short ids {short} bytes, 2 KiB ids {long} bytes");
    assert!(short < 3_000_000, "{short}");
    assert!(long < 30_000_000, "{long}");
}

#[tokio::test]
async fn a_tag_replaced_while_its_send_fails_is_not_put_back() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let key = format!("visitor:{VISITOR}");
    let take_first = || {
        let mut local = node.engine.local.lock().unwrap();
        let queue = local.queues.get_mut(&key).unwrap();
        let taken = queue.tags.remove(0);
        let sending = vec![(key.clone(), taken.clone(), taken.tag.clone())];
        take(&node.engine, &sending);
        taken
    };
    let queued = || {
        let local = node.engine.local.lock().unwrap();
        let tags = local.queues[&key].tags.iter();
        tags.map(|q| q.tag.direction).collect::<Vec<_>>()
    };

    // Taken for sending; the caller counter-votes meanwhile; the send fails: the vote taken
    // stays out, the counter-vote stays queued.
    tag_page(&node, "http://news.test/1", "slop", "belongs").await;
    let taken = take_first();
    tag_page(&node, "http://news.test/1", "slop", "does_not_belong").await;
    restore(&node.engine, vec![(key.clone(), taken)]);
    assert_eq!(queued(), [TagDirection::DoesNotBelong]);
    node.engine.in_flight.lock().unwrap().clear();

    // Not replaced: a failed send comes back.
    let taken = take_first();
    restore(&node.engine, vec![(key.clone(), taken)]);
    assert_eq!(queued(), [TagDirection::DoesNotBelong]);
}

fn writes(node: &Node) -> u64 {
    *node.engine.local_written.lock().unwrap()
}

#[tokio::test]
async fn a_burst_of_changes_is_one_write_and_a_restart_keeps_every_accepted_one() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let dir = tempfile::tempdir().unwrap();
    let vars = [NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)];
    let node = Node::start_in(dir.path(), &vars).await;
    for n in 0..5 {
        let url = format!("http://news.test/{n}");
        assert_eq!(tag_page(&node, &url, "slop", "belongs").await, 200);
        let allowed = json!({ "url": format!("http://allowed.test/{n}") });
        assert_eq!(node.post("/allowlist", allowed).await.status(), 204);
    }
    assert_eq!(writes(&node), 0, "nothing is written inside the window");
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    let made = writes(&node);
    assert!((1..=3).contains(&made), "10 changes made {made} writes");
    let (overrides, allowlist) = {
        let local = node.engine.local.lock().unwrap();
        (local.overrides.len(), local.allowlist.len())
    };
    assert_eq!((overrides, allowlist), (5, 5));

    // A change inside the window is flushed by a graceful stop.
    let last = json!({ "url": "http://news.test/last", "filter":"slop", "action": "belongs",
        "visitor": "visitor-bbbbbbbbbbbb" });
    assert_eq!(node.post("/tags", last).await.status(), 200);
    node.stop().await;
    let restarted = Node::start_in(dir.path(), &vars).await;
    let local = restarted.engine.local.lock().unwrap();
    assert_eq!(local.overrides.len(), 6);
    assert_eq!(local.allowlist.len(), 5);
    assert_eq!(local.queues[&format!("visitor:{VISITOR}")].tags.len(), 5);
}

#[tokio::test]
async fn a_failed_local_json_write_stays_pending_and_a_change_during_a_write_gets_its_own() {
    let node = Node::start(&[NO_INDEX]).await;
    let engine = &node.engine;
    let allow = |url: &str| {
        engine.local.lock().unwrap().allowlist.insert(url.into());
        super::store::changed(engine);
    };
    let mut seen = Vec::new();
    allow("page:a.test/1");
    let failed = super::store::persist_with(engine, |_, _| Err("full".to_owned()));
    assert!(failed.is_err());
    assert_eq!(writes(&node), 0);

    // The retry writes it; a change made while that write runs is not lost with it.
    let result = super::store::persist_with(engine, |_, bytes| {
        seen.push(bytes.len());
        allow("page:a.test/2");
        Ok(())
    });
    assert!(result.is_ok());
    assert_eq!(writes(&node), 1);
    let mut bytes = Vec::new();
    super::store::persist_with(engine, |_, json| {
        bytes = json.to_vec();
        Ok(())
    })
    .unwrap();
    assert_eq!(writes(&node), 2);
    assert!(String::from_utf8(bytes).unwrap().contains("a.test/2"));
    assert_eq!(seen.len(), 1);
}

#[tokio::test]
async fn reads_are_not_blocked_while_local_json_is_written() {
    let node = Node::start(&[NO_INDEX]).await;
    let allowed = json!({ "url": "http://allowed.test/1" });
    assert_eq!(node.post("/allowlist", allowed).await.status(), 204);
    let (started_tx, started) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let engine = node.engine.clone();
    let slow_write = tokio::task::spawn_blocking(move || {
        super::store::persist_with(&engine, |_, _| {
            started_tx.send(()).unwrap();
            released.recv().unwrap();
            Ok(())
        })
    });
    tokio::task::spawn_blocking(move || started.recv().unwrap())
        .await
        .unwrap();
    // The write is in flight: the state's lock is free, and the tag API and a read answer.
    assert!(node.engine.local.try_lock().is_ok());
    assert_eq!(
        node.post("/allowlist", json!({ "url": "http://allowed.test/2" }))
            .await
            .status(),
        204
    );
    let pending: Value = node.get(PENDING).await;
    assert!(pending.as_array().unwrap().is_empty());
    release.send(()).unwrap();
    slow_write.await.unwrap().unwrap();
    assert!(writes(&node) >= 1);
}

#[tokio::test]
async fn a_409_that_says_stale_drops_the_tag_but_delegated_or_unreadable_keeps_it() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let visitor = ("visitor", VISITOR);
    consent(&node, &host, visitor).await;
    held_tag(&node, visitor, None, 1, 0).await;
    let body = json!({ "maintainer": host.url, "visitor": VISITOR });
    let pending = async || -> usize {
        let pending: Vec<Pending> = node.get(PENDING).await;
        pending.iter().map(|p| p.tags.len()).sum()
    };
    host.tag_status.store(409, Ordering::SeqCst);
    for kept in [
        r#"{"error":"delegated"}"#,
        "",
        "not json",
        r#"{"error":"new"}"#,
    ] {
        *host.tag_body.lock().unwrap() = kept.into();
        let submitted: Submitted = node
            .post("/tags/submit", body.clone())
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(submitted, Submitted::default(), "{kept:?}");
        assert_eq!(pending().await, 1, "{kept:?}");
    }
    // Held after a retry; due now.
    for queue in node.engine.local.lock().unwrap().queues.values_mut() {
        for queued in queue.tags.iter_mut() {
            queued.send_at = Some(1);
        }
    }
    *host.tag_body.lock().unwrap() = r#"{"error":"stale"}"#.into();
    send_due(&node.engine).await;
    assert_eq!(pending().await, 0, "dropped");
    assert_eq!(host.tags.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn a_409_from_a_former_holder_keeps_the_tag_queued_and_it_is_sent_when_accepted() {
    let host = FiltersStub::start().await;
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let visitor = ("visitor", VISITOR);
    consent(&node, &host, visitor).await;
    let pending = async || -> Vec<String> {
        let pending: Vec<Pending> = node.get(PENDING).await;
        let tags = pending.iter().flat_map(|p| p.tags.iter());
        tags.map(|q| q.tag.id.clone()).collect()
    };
    for n in [1, 2] {
        held_tag(&node, visitor, None, n, 0).await;
    }

    // The holder is none any more: both tags are tried, neither is lost.
    host.tag_status.store(409, Ordering::SeqCst);
    send_due(&node.engine).await;
    assert_eq!(host.tags.lock().unwrap().len(), 2, "both tried");
    assert_eq!(pending().await, ["page:news.test/1", "page:news.test/2"]);

    // A submission is no different, and counts nothing as rejected.
    let body = json!({ "maintainer": host.url, "visitor": VISITOR });
    let submitted: Submitted = node.post("/tags/submit", body).await.json().await.unwrap();
    assert_eq!(submitted, Submitted::default());
    assert_eq!(pending().await.len(), 2);

    // Held again by the retry delay; due, and accepted now.
    host.tag_status.store(202, Ordering::SeqCst);
    for queue in node.engine.local.lock().unwrap().queues.values_mut() {
        for queued in queue.tags.iter_mut() {
            assert!(queued.send_at.is_some_and(|at| at > unix_now()), "delayed");
            queued.send_at = Some(1);
        }
    }
    send_due(&node.engine).await;
    assert!(pending().await.is_empty());
}
