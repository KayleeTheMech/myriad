use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde_json::{Value, json};

use common::{FilterSet, SearchResponse, Tier, signing};

use super::*;
use crate::peers;
use crate::testutil::*;

fn filter_entry(host: &FiltersStub, name: &str) -> Value {
    let key = signing::encode_key(&host.key.verifying_key());
    json!({ "url": format!("{}/filters/{name}", host.url), "key": key })
}

async fn subscribe_as(node: &Node, user: &str, entry: &Value) -> (u16, String) {
    let mut body = entry.clone();
    body["user"] = json!(user);
    let response = node.post("/users/subscriptions", body).await;
    let status = response.status().as_u16();
    (status, response.text().await.unwrap())
}

fn badges(response: &SearchResponse) -> Vec<(&str, Vec<String>)> {
    let results = response.results.iter();
    results
        .map(|r| (r.url.as_str(), r.labels.clone()))
        .collect()
}

#[tokio::test]
async fn a_users_subscription_badges_only_that_users_results_and_survives_a_restart() {
    let host = FiltersStub::start().await;
    host.publish("slop", Tier::Block, 1, &[]);
    host.publish("extra", Tier::Label, 1, &["page:p.test/1"]);
    host.index(&[("slop", Tier::Block), ("extra", Tier::Label)]);
    let index = IndexStub::start(vec![page("p.test", 1), page("p.test", 2)]).await;
    let dir = tempfile::tempdir().unwrap();
    let subscriptions = host.entry("slop", "block");
    // The operator leaves the host's `extra` label out (2.14); a user may take it.
    let vars = [
        ("MYRIAD_INDEX_URL", index.url.as_str()),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_EXCLUDED_LABELS", "extra"),
    ];
    let node = Node::start_in(dir.path(), &vars).await;
    node.poll().await;
    register_user(&node, "alice", &login_secret()).await;
    register_user(&node, "bob", &login_secret()).await;

    let extra = filter_entry(&host, "extra");
    let preview = format!(
        "/users/subscriptions/preview?url={}/filters/extra&key={}",
        host.url,
        signing::encode_key(&host.key.verifying_key())
    );
    let shown: Value = node.get(&preview).await;
    assert_eq!(shown["subscribable"], true);
    assert_eq!(shown["filter"]["name"], "extra");
    assert_eq!(shown["fingerprint"].as_str().unwrap().len(), 8);
    assert_eq!(subscribe_as(&node, "alice", &extra).await.0, 204);

    let p1 = "http://p.test/1";
    let alice = node.search("q=x&user=alice").await;
    assert_eq!(badges(&alice)[0], (p1, vec!["extra".to_owned()]));
    for query in ["q=x&user=bob", "q=x"] {
        let other = node.search(query).await;
        assert!(
            badges(&other)[0].1.is_empty(),
            "{query}: {:?}",
            badges(&other)
        );
    }
    // Never node-wide: not in `/filters` for the index and crawler.
    let set: FilterSet = node.get("/filters").await;
    assert!(set.releases.iter().all(|r| r.name() != "extra"));
    // Listed for her as a label filter without a default role, tagged by her only.
    let subscribed: Value = node.get("/filters/subscribed?user=alice").await;
    let last = subscribed.as_array().unwrap().last().unwrap().clone();
    assert_eq!(
        (last["filter"].clone(), last["source"].clone()),
        (json!("extra"), json!("user"))
    );
    assert_eq!(last["use"], "label");
    assert!(last.get("default_role").is_none());
    let tag = |user: &str| json!({ "url": "http://p.test/2", "filter":"extra", "action": "belongs", "user": user });
    assert_eq!(node.post("/tags", tag("alice")).await.status(), 200);
    assert_eq!(node.post("/tags", tag("bob")).await.status(), 400);
    let mine: Value = node.get("/users/subscriptions?user=alice").await;
    assert_eq!(mine[0]["filter"], "extra");
    node.stop().await;

    // Kept with the user and its release across a restart, before any poll.
    let node = Node::start_in(dir.path(), &vars).await;
    let alice = node.search("q=x&user=alice").await;
    assert_eq!(badges(&alice)[0], (p1, vec!["extra".to_owned()]));
    // Removed: gone from her results and from the node's held filters.
    let body = json!({ "user": "alice", "url": format!("{}/filters/extra", host.url) });
    assert_eq!(
        node.post("/users/subscriptions/remove", body)
            .await
            .status(),
        204
    );
    assert!(node.engine.user_filters.read().unwrap().is_empty());
    let alice = node.search("q=x&user=alice").await;
    assert!(badges(&alice)[0].1.is_empty());
}

#[tokio::test]
async fn untrusted_hosts_changed_keys_and_the_caps_are_refused_and_filters_shared() {
    let (host, stranger) = (FiltersStub::start().await, FiltersStub::start().await);
    host.publish("slop", Tier::Block, 1, &[]);
    for name in ["conf", "a", "b", "c"] {
        host.publish(name, Tier::Label, 1, &[]);
    }
    stranger.publish("other", Tier::Label, 1, &[]);
    let subscriptions = [host.entry("slop", "block"), host.entry("conf", "label")].join(",");
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_MAX_USER_FILTERS", "2"),
        ("MYRIAD_MAX_USER_FILTERS_NODE", "3"),
        ("MYRIAD_OUTSIDE_FILTERS_PER_USER", "0"),
    ])
    .await;
    for user in ["alice", "bob"] {
        register_user(&node, user, &login_secret()).await;
    }
    let (status, reason) = subscribe_as(&node, "alice", &filter_entry(&stranger, "other")).await;
    assert_eq!(status, 403);
    assert!(reason.contains("outside the trusted network"), "{reason}");
    let mut changed = filter_entry(&host, "slop");
    changed["key"] = json!(signing::encode_key(&random_key().verifying_key()));
    let (status, reason) = subscribe_as(&node, "alice", &changed).await;
    assert_eq!(
        (status, reason.contains("changed")),
        (403, true),
        "{reason}"
    );
    // A configured filter of the same URL and key: no second fetch, no second hold.
    assert_eq!(
        subscribe_as(&node, "alice", &filter_entry(&host, "conf"))
            .await
            .0,
        204
    );
    assert!(node.engine.user_filters.read().unwrap().is_empty());
    assert_eq!(
        subscribe_as(&node, "alice", &filter_entry(&host, "a"))
            .await
            .0,
        204
    );
    // Per user: two.
    let (status, reason) = subscribe_as(&node, "alice", &filter_entry(&host, "b")).await;
    assert_eq!(
        (status, reason.contains("MYRIAD_MAX_USER_FILTERS")),
        (403, true),
        "{reason}"
    );
    // Per node: three users' filters (`conf`, `a`, `b`); `c` is one too many; `a` is shared.
    assert_eq!(
        subscribe_as(&node, "bob", &filter_entry(&host, "b"))
            .await
            .0,
        204
    );
    let (status, reason) = subscribe_as(&node, "bob", &filter_entry(&host, "c")).await;
    assert_eq!(
        (status, reason.contains("MYRIAD_MAX_USER_FILTERS_NODE")),
        (403, true),
        "{reason}"
    );
    assert_eq!(
        subscribe_as(&node, "bob", &filter_entry(&host, "a"))
            .await
            .0,
        204
    );
    assert_eq!(
        node.engine.user_filters.read().unwrap().len(),
        2,
        "a and b, once each"
    );
}

#[test]
fn the_poll_interval_is_whole_hours_and_never_zero() {
    let hours = |value: &str| {
        let value = value.to_owned();
        Config::from_vars(move |name| {
            (name == "MYRIAD_USER_FILTER_POLL_HOURS").then(|| value.clone())
        })
    };
    assert_eq!(
        hours("2").unwrap().user_filter_poll,
        Duration::from_secs(7200)
    );
    assert!(
        hours("0")
            .unwrap_err()
            .contains("MYRIAD_USER_FILTER_POLL_HOURS")
    );
    assert!(hours("1.5").is_err());
    let default = Config::from_vars(|_| None).unwrap();
    assert_eq!(default.user_filter_poll, Duration::from_secs(3600));
}

/// A peer engine stand-in whose signed info names `host` (key and URL) as its filters service.
async fn peer_naming(peer_key: &ed25519_dalek::SigningKey, host: &FiltersStub) -> String {
    let (peer_key, filters_key) = (
        peer_key.clone(),
        signing::encode_key(&host.key.verifying_key()),
    );
    let filters_url = host.url.clone();
    let handler = move |body: axum::body::Bytes| async move {
        let stamp: common::Stamp = serde_json::from_slice(&body).unwrap();
        let info = common::NodeInfo {
            nonce: stamp.nonce,
            key: signing::encode_key(&peer_key.verifying_key()),
            filters_key: Some(filters_key),
            filters_url: Some(filters_url),
            version: "test".into(),
            ..common::NodeInfo::default()
        };
        let body = serde_json::to_vec(&info).unwrap();
        (crate::keys::sign(&peer_key, &body), body).into_response()
    };
    let router = axum::Router::new().route("/federation/info", axum::routing::post(handler));
    serve(router).await
}

#[tokio::test]
async fn a_filters_host_a_high_trust_peer_names_is_subscribable() {
    let (named, other) = (FiltersStub::start().await, FiltersStub::start().await);
    named.publish("theirs", Tier::Label, 1, &[]);
    named.publish("more", Tier::Label, 1, &[]);
    other.publish("theirs", Tier::Label, 1, &[]);
    let (high_key, low_key) = (random_key(), random_key());
    let high = peer_naming(&high_key, &named).await;
    let low = peer_naming(&low_key, &other).await;
    let peers = format!(
        "{high} high {},{low} low {}",
        signing::encode_key(&high_key.verifying_key()),
        signing::encode_key(&low_key.verifying_key())
    );
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_OUTSIDE_FILTERS_PER_USER", "0"),
    ])
    .await;
    register_user(&node, "alice", &login_secret()).await;
    let theirs = filter_entry(&named, "theirs");
    // Not before the peer's info is known.
    assert_eq!(subscribe_as(&node, "alice", &theirs).await.0, 403);
    peers::refresh_info(&node.engine).await;
    assert_eq!(subscribe_as(&node, "alice", &theirs).await.0, 204);
    // A low-trust peer's filters service is not enough.
    let (status, reason) = subscribe_as(&node, "alice", &filter_entry(&other, "theirs")).await;
    assert_eq!(status, 403, "{reason}");
    // The web's locator fragment is no part of the URL.
    let mut located = filter_entry(&named, "theirs");
    located["url"] = json!(format!("{}/filters/theirs#key=x", named.url));
    let (status, reason) = subscribe_as(&node, "alice", &located).await;
    assert!(
        status == 403 && reason.contains("already"),
        "{status} {reason}"
    );
    // A suspended peer is not high trust now: its filters service no longer counts.
    let url = node.engine.config.peers[0].url.clone();
    node.engine
        .saved
        .lock()
        .unwrap()
        .entry(url)
        .or_default()
        .suspended_until = Some(peers::unix_now() + 600);
    let (status, reason) = subscribe_as(&node, "alice", &filter_entry(&named, "more")).await;
    assert!(
        status == 403 && reason.contains("outside the trusted network"),
        "{status} {reason}"
    );
}

fn held_version(node: &Node) -> u64 {
    let held = node.engine.user_filters.read().unwrap();
    held[0].release.as_ref().unwrap().version()
}

#[tokio::test]
async fn a_filter_whose_host_is_not_trusted_is_paused_and_resumes_when_trust_returns() {
    let named = FiltersStub::start().await;
    named.publish("theirs", Tier::Label, 1, &["page:p.test/1"]);
    let index = IndexStub::start(vec![page("p.test", 1)]).await;
    let peer_key = random_key();
    let peer = peer_naming(&peer_key, &named).await;
    let peers = format!(
        "{peer} high {}",
        signing::encode_key(&peer_key.verifying_key())
    );
    let node = Node::start(&[("MYRIAD_INDEX_URL", &index.url), ("MYRIAD_PEERS", &peers)]).await;
    register_user(&node, "alice", &login_secret()).await;
    peers::refresh_info(&node.engine).await;
    let theirs = filter_entry(&named, "theirs");
    assert_eq!(subscribe_as(&node, "alice", &theirs).await.0, 204);
    let applied = async || {
        let alice = node.search("q=x&user=alice").await;
        badges(&alice)[0].1.clone()
    };
    let shown = async || {
        let subscribed: Value = node.get("/filters/subscribed?user=alice").await;
        let last = subscribed.as_array().unwrap().last().unwrap().clone();
        let mine: Value = node.get("/users/subscriptions?user=alice").await;
        (last, mine[0].clone())
    };
    let (http, mut waiting) = (reqwest::Client::new(), HashSet::new());

    // Trusted: applied, polled, not marked.
    assert_eq!(applied().await, ["theirs"]);
    let (listed, own) = shown().await;
    assert!(listed.get("paused").is_none() && own.get("paused").is_none());
    named.publish("theirs", Tier::Label, 2, &["page:p.test/1"]);
    poll(&node.engine, &http, true, &mut waiting).await;
    assert_eq!(held_version(&node), 2);

    // Each way the host stops being trusted pauses the filter: suspended, another `filters_url`, no
    // info that names the host (the restart test covers a peer demoted or removed).
    let url = node.engine.config.peers[0].url.clone();
    let suspend = |until: Option<u64>| {
        let mut saved = node.engine.saved.lock().unwrap();
        saved.entry(url.clone()).or_default().suspended_until = until;
    };
    let filters_url = |value: Option<String>| {
        let mut runtime = node.engine.runtime.lock().unwrap();
        let (info, _) = runtime[0].info.as_mut().unwrap();
        info.filters_url = value;
    };
    let original = Some(named.url.clone());
    let mut version = 2;
    for case in ["suspended", "another address", "no info"] {
        match case {
            "suspended" => suspend(Some(peers::unix_now() + 600)),
            "another address" => filters_url(Some("http://elsewhere.test:29175".into())),
            _ => node.engine.runtime.lock().unwrap()[0].info = None,
        }
        assert!(applied().await.is_empty(), "{case}: not applied");
        let (listed, own) = shown().await;
        for entry in [&listed, &own] {
            let reason = entry["paused"].as_str().unwrap_or_default();
            assert!(
                reason.contains("neither fetched nor applied"),
                "{case}: {entry}"
            );
        }
        // Stored and held, not polled: the newer release stays unread.
        assert_eq!(own["filter"], "theirs");
        version += 1;
        named.publish("theirs", Tier::Label, version, &["page:p.test/1"]);
        poll(&node.engine, &http, true, &mut waiting).await;
        assert_eq!(held_version(&node), version - 1, "{case}: not polled");
        assert_eq!(waiting.len(), 1, "{case}");
        let tag = json!({ "url": "http://p.test/1", "filter":"theirs", "action": "belongs", "user": "alice" });
        assert_eq!(
            node.post("/tags", tag).await.status(),
            400,
            "{case}: no tagging"
        );

        // Trust returns: applied again at once from the held release, polled on the next tick.
        match case {
            "suspended" => suspend(None),
            "another address" => filters_url(original.clone()),
            _ => peers::refresh_info(&node.engine).await,
        }
        assert_eq!(applied().await, ["theirs"], "{case}: resumed");
        poll(&node.engine, &http, false, &mut waiting).await;
        assert_eq!(
            held_version(&node),
            version,
            "{case}: fetched once trusted again"
        );
        assert!(waiting.is_empty(), "{case}");
        version += 1;
        named.publish("theirs", Tier::Label, version, &["page:p.test/1"]);
        // Between polls nothing is fetched for a filter that never paused.
        poll(&node.engine, &http, false, &mut waiting).await;
        assert_eq!(held_version(&node), version - 1, "{case}");
        poll(&node.engine, &http, true, &mut waiting).await;
        assert_eq!(held_version(&node), version, "{case}");
    }
}

#[tokio::test]
async fn a_filter_stays_stored_when_its_peer_is_demoted_or_removed_and_returns_with_it() {
    let named = FiltersStub::start().await;
    named.publish("theirs", Tier::Label, 1, &["page:p.test/1"]);
    let index = IndexStub::start(vec![page("p.test", 1)]).await;
    let peer_key = random_key();
    let peer = peer_naming(&peer_key, &named).await;
    let key = signing::encode_key(&peer_key.verifying_key());
    let dir = tempfile::tempdir().unwrap();
    let theirs = filter_entry(&named, "theirs");
    let start = async |peers: &str| {
        let vars = [
            ("MYRIAD_INDEX_URL", index.url.as_str()),
            ("MYRIAD_PEERS", peers),
        ];
        let node = Node::start_in(dir.path(), &vars).await;
        peers::refresh_info(&node.engine).await;
        node
    };
    let state = async |node: &Node| {
        let alice = node.search("q=x&user=alice").await;
        let mine: Value = node.get("/users/subscriptions?user=alice").await;
        (
            badges(&alice)[0].1.clone(),
            mine[0]["paused"].is_string(),
            mine.as_array().unwrap().len(),
        )
    };

    let node = start(&format!("{peer} high {key}")).await;
    register_user(&node, "alice", &login_secret()).await;
    assert_eq!(subscribe_as(&node, "alice", &theirs).await.0, 204);
    assert_eq!(state(&node).await, (vec!["theirs".to_owned()], false, 1));
    node.stop().await;

    for (peers, what) in [
        (format!("{peer} low {key}"), "demoted to low"),
        (String::new(), "removed from MYRIAD_PEERS"),
    ] {
        let node = start(&peers).await;
        assert_eq!(state(&node).await, (vec![], true, 1), "{what}");
        node.stop().await;
    }
    // Back as a high-trust peer: applied from the held release, nothing subscribed again.
    let node = start(&format!("{peer} high {key}")).await;
    assert_eq!(state(&node).await, (vec!["theirs".to_owned()], false, 1));
}

/// A hosted node's own users may name its filters by the public address peers know them by
/// (`MYRIAD_PUBLIC_FILTERS_URL`); the engine keeps and fetches them at its hosted address.
#[tokio::test]
async fn the_nodes_own_filters_by_their_public_address_are_kept_at_the_hosted_one() {
    let hosted = FiltersStub::start().await;
    hosted.publish("trans", Tier::Label, 1, &[]);
    hosted.index(&[("trans", Tier::Label)]);
    let public = "https://node.example.org:29175";
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_HOSTED_FILTERS_URL", &hosted.url),
        ("MYRIAD_PUBLIC_FILTERS_URL", public),
        ("MYRIAD_OUTSIDE_FILTERS_PER_USER", "0"),
    ])
    .await;
    node.poll().await;
    register_user(&node, "alice", &login_secret()).await;
    let mut entry = filter_entry(&hosted, "trans");
    entry["url"] = json!(format!("{public}/filters/trans#key=x"));
    let (status, reason) = subscribe_as(&node, "alice", &entry).await;
    assert_eq!(status, 204, "{reason}");
    let own: Value = node.get("/users/subscriptions?user=alice").await;
    assert_eq!(
        own[0]["url"],
        json!(format!("{}/filters/trans", hosted.url))
    );
    // The filters page shows it at the public address, for users of other nodes to copy.
    let shown: Value = node.get("/filters/subscribed?user=alice").await;
    let shown = shown
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["filter"] == "trans");
    assert_eq!(
        shown.unwrap()["url"],
        json!(format!("{public}/filters/trans"))
    );
    // The same filter by either address is one subscription.
    entry["url"] = json!(format!("{}/filters/trans", hosted.url));
    let (status, reason) = subscribe_as(&node, "alice", &entry).await;
    assert!(
        status == 403 && reason.contains("already"),
        "{status} {reason}"
    );
    let body = json!({ "user": "alice", "url": format!("{public}/filters/trans") });
    let removed = node.post("/users/subscriptions/remove", body).await;
    assert_eq!(removed.status(), 204);
    // Another public origin is still refused.
    entry["url"] = json!("https://elsewhere.example.org:29175/filters/trans");
    assert_eq!(subscribe_as(&node, "alice", &entry).await.0, 403);
}

/// A server counting every request, standing in for an address a user names.
async fn counting_server() -> (String, Arc<AtomicUsize>) {
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let router = axum::Router::new().fallback(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        async { StatusCode::NOT_FOUND }
    });
    (serve(router).await, count)
}

#[tokio::test]
async fn a_trusted_key_counts_only_at_its_own_origin_and_nothing_else_is_fetched() {
    let host = FiltersStub::start().await;
    host.publish("slop", Tier::Block, 1, &[]);
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_SUBSCRIPTIONS", &host.entry("slop", "block")),
        ("MYRIAD_OUTSIDE_FILTERS_PER_USER", "0"),
    ])
    .await;
    register_user(&node, "alice", &login_secret()).await;
    let (elsewhere, requests) = counting_server().await;
    let key = signing::encode_key(&host.key.verifying_key());
    let copy = json!({ "url": format!("{elsewhere}/filters/cats"), "key": key });
    let (status, reason) = subscribe_as(&node, "alice", &copy).await;
    assert_eq!(status, 403);
    assert!(reason.contains("outside the trusted network"), "{reason}");
    let preview = format!("/users/subscriptions/preview?url={elsewhere}/filters/cats&key={key}");
    let shown: Value = node.get(&preview).await;
    assert_eq!(shown["subscribable"], false);
    assert_eq!(requests.load(Ordering::SeqCst), 0, "nothing fetched");
}

#[tokio::test]
async fn block_releases_concurrent_requests_and_suspended_users_are_refused() {
    let host = FiltersStub::start().await;
    host.publish("slop", Tier::Block, 1, &[]);
    host.publish("blocky", Tier::Block, 1, &[]);
    for n in 0..5 {
        host.publish(&format!("l{n}"), Tier::Label, 1, &[]);
    }
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start_in(
        dir.path(),
        &[
            ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
            ("MYRIAD_SUBSCRIPTIONS", &host.entry("slop", "block")),
            ("MYRIAD_MAX_USER_FILTERS", "2"),
        ],
    )
    .await;
    let (alice_key, _) = register_user(&node, "alice", &login_secret()).await;
    // A block-tier release, even named a label by the user and without an index.
    let (status, reason) = subscribe_as(&node, "alice", &filter_entry(&host, "blocky")).await;
    assert_eq!((status, reason.contains("block")), (403, true), "{reason}");
    // Five at once against a cap of two: two are stored, however they interleave.
    let entry = |n: u32| filter_entry(&host, &format!("l{n}"));
    let (e0, e1, e2, e3, e4) = (entry(0), entry(1), entry(2), entry(3), entry(4));
    let (a, b, c, d, e) = tokio::join!(
        subscribe_as(&node, "alice", &e0),
        subscribe_as(&node, "alice", &e1),
        subscribe_as(&node, "alice", &e2),
        subscribe_as(&node, "alice", &e3),
        subscribe_as(&node, "alice", &e4),
    );
    let statuses = [a, b, c, d, e];
    assert_eq!(
        statuses.iter().filter(|(s, _)| *s == 204).count(),
        2,
        "{statuses:?}"
    );
    let all: UserFilters = datadir::load(dir.path(), FILE).unwrap();
    assert_eq!(all["alice"].len(), 2);

    // Suspended at the root: no longer a user on the `user=` routes.
    let hash = signing::key_hash(&signing::encode_key(&alice_key.verifying_key()));
    datadir::update(
        dir.path(),
        "revoked",
        |revoked: &mut Vec<common::Revocation>| {
            revoked.push(common::Revocation {
                role: common::CertificateRole::Tagger,
                key: hash.clone(),
                reason: None,
                successor: None,
            });
            Some(())
        },
    )
    .unwrap();
    let subscribed = reqwest::get(format!("{}/filters/subscribed?user=alice", node.user))
        .await
        .unwrap();
    assert_eq!(subscribed.status(), 400);
    let mine = reqwest::get(format!("{}/users/subscriptions?user=alice", node.user)).await;
    assert_eq!(mine.unwrap().status(), 400);
}

#[tokio::test]
async fn names_stay_across_restarts_tags_go_where_queued_and_followed_filters_avoid_them() {
    let (p, q) = (FiltersStub::start().await, FiltersStub::start().await);
    for host in [&p, &q] {
        host.publish("base", Tier::Label, 1, &[]);
        host.publish("cats", Tier::Label, 1, &[]);
    }
    q.publish("dogs", Tier::Label, 1, &[]);
    p.publish("dogs", Tier::Label, 1, &[]);
    // `base` from both hosts makes both keys trusted at their origins.
    let configured = format!("{},{}", p.entry("base", "label"), q.entry("base", "label"));
    let dir = tempfile::tempdir().unwrap();
    let vars = [
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_SUBSCRIPTIONS", configured.as_str()),
    ];
    let node = Node::start_in(dir.path(), &vars).await;
    for user in ["zed", "aaa"] {
        register_user(&node, user, &login_secret()).await;
    }
    assert_eq!(
        subscribe_as(&node, "zed", &filter_entry(&p, "cats"))
            .await
            .0,
        204
    );
    assert_eq!(
        subscribe_as(&node, "aaa", &filter_entry(&q, "cats"))
            .await
            .0,
        204
    );
    let q_key = signing::encode_key(&q.key.verifying_key());
    let q_cats = format!("cats@{}", &q_key[..8]);
    let names = |node: &Node| {
        let held = node.engine.user_filters.read().unwrap();
        held.iter()
            .map(|l| (l.subscription.url.clone(), l.name.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    assert_eq!(names(&node)[&format!("{}/filters/cats", p.url)], "cats");
    // Zed's held tag on `cats` (P's) and his consent for P.
    let consent = json!({ "maintainer": p.url, "user": "zed" });
    assert_eq!(node.post("/tags/submit", consent).await.status(), 200);
    let tag = json!({ "url": "http://z.test/1", "filter":"cats", "action": "belongs",
        "user": "zed", "hold_secs": 0 });
    assert_eq!(node.post("/tags", tag).await.status(), 200);
    node.stop().await;

    // After a restart, `aaa`'s filter (earlier by user name) does not take the name `cats`,
    // and zed's tag goes to P, where it was queued for.
    let node = Node::start_in(dir.path(), &vars).await;
    assert_eq!(names(&node)[&format!("{}/filters/cats", p.url)], "cats");
    assert_eq!(names(&node)[&format!("{}/filters/cats", q.url)], q_cats);
    crate::local::send_due(&node.engine).await;
    assert_eq!(p.tags.lock().unwrap().len(), 1);
    assert_eq!(p.tags.lock().unwrap()[0].filter, "cats");
    assert!(q.tags.lock().unwrap().is_empty());

    // A user filter holds `dogs` (P's); Q's index names a label `dogs`: the followed one
    // gets another name.
    assert_eq!(
        subscribe_as(&node, "zed", &filter_entry(&p, "dogs"))
            .await
            .0,
        204
    );
    q.index(&[("base", Tier::Label), ("dogs", Tier::Label)]);
    node.poll().await;
    let node_names: Vec<String> = node
        .engine
        .filters
        .read()
        .unwrap()
        .iter()
        .map(|l| l.name.clone())
        .collect();
    assert!(
        node_names.contains(&format!("dogs@{}", &q_key[..8])),
        "{node_names:?}"
    );
    assert!(!node_names.contains(&"dogs".to_owned()));

    // Another key at a URL only a user holds says nothing about that user (L2).
    let other = signing::encode_key(&random_key().verifying_key());
    let preview = format!(
        "/users/subscriptions/preview?url={}/filters/cats&key={other}",
        p.url
    );
    let shown: Value = node.get(&preview).await;
    let reason = shown["reason"].as_str().unwrap();
    assert!(!reason.contains("changed"), "{reason}");
}

#[tokio::test]
async fn a_user_applies_outside_filters_up_to_the_cap_and_a_bar_pauses_them() {
    let host = FiltersStub::start().await;
    for name in ["o1", "o2", "o3"] {
        host.publish(name, Tier::Label, 1, &["page:p.test/1"]);
    }
    let index = IndexStub::start(vec![page("p.test", 1)]).await;
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", index.url.as_str()),
        ("MYRIAD_OUTSIDE_FILTERS_PER_USER", "2"),
    ])
    .await;
    for user in ["alice", "bob"] {
        register_user(&node, user, &login_secret()).await;
    }
    let key = signing::encode_key(&host.key.verifying_key());
    let preview = |name: &str, user: &str| {
        let user = if user.is_empty() {
            String::new()
        } else {
            format!("&user={user}")
        };
        format!(
            "/users/subscriptions/preview?url={}/filters/{name}&key={key}{user}",
            host.url
        )
    };

    // Anonymous visitors keep the node's filters only.
    let shown: Value = node.get(&preview("o1", "")).await;
    assert_eq!(shown["subscribable"], false);
    assert!(shown["reason"].as_str().unwrap().contains("log in"));
    let shown: Value = node.get(&preview("o1", "alice")).await;
    assert_eq!(shown["subscribable"], true);
    assert_eq!(shown["outside"], json!({ "used": 0, "cap": 2 }));

    for name in ["o1", "o2"] {
        let entry = filter_entry(&host, name);
        assert_eq!(subscribe_as(&node, "alice", &entry).await.0, 204, "{name}");
    }
    let (status, reason) = subscribe_as(&node, "alice", &filter_entry(&host, "o3")).await;
    assert_eq!(status, 403);
    assert!(
        reason.contains("MYRIAD_OUTSIDE_FILTERS_PER_USER"),
        "{reason}"
    );
    let shown: Value = node.get(&preview("o3", "alice")).await;
    assert_eq!(shown["subscribable"], false);

    // Applied for alice only, marked outside with the count and cap.
    let first = || async { badges(&node.search("q=x&user=alice").await)[0].1.clone() };
    let mut applied = first().await;
    applied.sort();
    assert_eq!(applied, ["o1", "o2"]);
    for query in ["q=x&user=bob", "q=x"] {
        assert!(badges(&node.search(query).await)[0].1.is_empty(), "{query}");
    }
    let subscribed: Value = node.get("/filters/subscribed?user=alice").await;
    let o1 = subscribed
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["filter"] == "o1")
        .unwrap();
    assert_eq!(o1["outside"], json!({ "used": 2, "cap": 2 }));
    assert!(o1.get("paused").is_none());
    let mine: Value = node.get("/users/subscriptions?user=alice").await;
    assert_eq!(mine[0]["outside"], true);
    let users: Value = node.get("/users/outside").await;
    assert_eq!(
        users,
        json!([{ "user": "alice", "filters":2, "barred": false }])
    );

    // Polled although the host is outside the trusted network.
    let (http, mut waiting) = (reqwest::Client::new(), HashSet::new());
    host.publish("o1", Tier::Label, 2, &["page:p.test/1"]);
    poll(&node.engine, &http, true, &mut waiting).await;
    let version = |name: &str| {
        let held = node.engine.user_filters.read().unwrap();
        held.iter()
            .find(|l| l.name == name)
            .unwrap()
            .release
            .as_ref()
            .unwrap()
            .version()
    };
    assert_eq!(version("o1"), 2);

    // Barred: stored, neither applied, fetched nor addable.
    let bar = |barred: bool| {
        node.post(
            "/users/outside/bar",
            json!({ "user": "alice", "barred": barred }),
        )
    };
    assert_eq!(bar(true).await.status(), 204);
    assert!(first().await.is_empty());
    let mine: Value = node.get("/users/subscriptions?user=alice").await;
    assert!(mine[0]["paused"].as_str().unwrap().contains("barred"));
    host.publish("o1", Tier::Label, 3, &["page:p.test/1"]);
    poll(&node.engine, &http, true, &mut waiting).await;
    assert_eq!(version("o1"), 2, "not fetched while barred");
    let removed = json!({ "user": "alice", "url": format!("{}/filters/o2", host.url) });
    assert_eq!(
        node.post("/users/subscriptions/remove", removed)
            .await
            .status(),
        204
    );
    let (status, reason) = subscribe_as(&node, "alice", &filter_entry(&host, "o3")).await;
    assert_eq!(status, 403);
    assert!(reason.contains("barred"), "{reason}");
    // Bob is not barred, and the held filter is shared.
    assert_eq!(
        subscribe_as(&node, "bob", &filter_entry(&host, "o3"))
            .await
            .0,
        204
    );
    let users: Value = node.get("/users/outside").await;
    assert_eq!(
        users[0],
        json!({ "user": "alice", "filters":1, "barred": true })
    );

    // The bar lifted: applied again, and fetched on the next tick.
    assert_eq!(bar(false).await.status(), 204);
    assert_eq!(first().await, ["o1"]);
    poll(&node.engine, &http, false, &mut waiting).await;
    assert_eq!(version("o1"), 3);
    let nobody = json!({ "user": "nobody", "barred": true });
    assert_eq!(node.post("/users/outside/bar", nobody).await.status(), 400);
}

#[tokio::test]
async fn an_outside_filter_on_a_private_address_is_refused_unless_the_operator_allows_it() {
    let host = FiltersStub::start().await;
    host.publish("o1", Tier::Label, 1, &[]);
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS", "false"),
    ])
    .await;
    register_user(&node, "alice", &login_secret()).await;
    let (status, reason) = subscribe_as(&node, "alice", &filter_entry(&host, "o1")).await;
    assert_eq!(status, 403);
    assert!(reason.contains("public address"), "{reason}");
    let key = signing::encode_key(&host.key.verifying_key());
    let preview = format!(
        "/users/subscriptions/preview?url={}/filters/o1&key={key}&user=alice",
        host.url
    );
    let shown: Value = node.get(&preview).await;
    assert!(shown.get("filter").is_none());
}

/// `GET /filters` marks for the index's terms (D0045) the favor, disfavor and label filters of
/// the node's own filters service and of a high-trust peer's, never a block filter or a
/// stranger's.
#[tokio::test]
async fn the_filter_set_marks_own_and_trusted_peer_filters_for_the_index() {
    let (own, named, stranger) = (
        FiltersStub::start().await,
        FiltersStub::start().await,
        FiltersStub::start().await,
    );
    own.publish("useful", Tier::Label, 1, &["page:a.test/1"]);
    own.publish("slop", Tier::Block, 1, &["page:b.test/1"]);
    named.publish("theirs", Tier::Label, 1, &[]);
    stranger.publish("other", Tier::Label, 1, &[]);
    let peer_key = random_key();
    let peer = peer_naming(&peer_key, &named).await;
    let peers = format!(
        "{peer} high {}",
        signing::encode_key(&peer_key.verifying_key())
    );
    let subscriptions = [
        own.entry("useful", "favor"),
        own.entry("slop", "block"),
        named.entry("theirs", "disfavor"),
        stranger.entry("other", "label"),
    ]
    .join(",");
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", "http://127.0.0.1:1"),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_HOSTED_FILTERS_URL", &own.url),
    ])
    .await;
    let own_key = signing::encode_key(&own.key.verifying_key());
    *node.engine.hosted.lock().unwrap() = Some(common::FilterIndex {
        host_key: own_key.clone(),
        day: 0,
        filters: Vec::new(),
        signature: String::new(),
    });
    node.poll().await;
    let marked = async || -> Vec<(String, bool)> {
        let set: FilterSet = node.get("/filters").await;
        let mut marked: Vec<(String, bool)> = set
            .releases
            .iter()
            .map(|r| (r.name().to_owned(), r.in_index))
            .collect();
        marked.sort();
        marked
    };
    let before = [
        ("other".to_owned(), false),
        ("slop".to_owned(), false),
        ("theirs".to_owned(), false),
        ("useful".to_owned(), true),
    ];
    // The peer's filters service counts once its info is known.
    assert_eq!(marked().await, before);
    peers::refresh_info(&node.engine).await;
    let mut after = before.clone();
    after[2].1 = true;
    assert_eq!(marked().await, after);
    let set: FilterSet = node.get("/filters").await;
    let useful = set.releases.iter().find(|r| r.name() == "useful").unwrap();
    assert_eq!(useful.term(), Some(format!("{own_key}/useful")));
}
