use std::time::Duration;

use serde_json::json;

use common::{
    FILTER_EVENTS, FilterEvent, FilterEventKind, FilterSet, Role, SearchResponse, SearchResult,
    Tier, signing,
};

use super::*;
use crate::peers;
use crate::testutil::*;

const NO_INDEX: (&str, &str) = ("MYRIAD_INDEX_URL", "http://127.0.0.1:1");

fn held(set: &FilterSet) -> Vec<(&str, Tier, Option<Role>, u64)> {
    set.releases
        .iter()
        .map(|r| {
            let m = &r.manifest;
            (m.filter.as_str(), m.tier, r.default_role, m.version)
        })
        .collect()
}

async fn bytes(node: &Node, path: &str) -> (u16, Vec<u8>) {
    let response = reqwest::get(format!("{}{path}", node.user)).await.unwrap();
    let status = response.status().as_u16();
    (status, response.bytes().await.unwrap().to_vec())
}

async fn version(node: &Node, filter: &str) -> Option<u64> {
    let set: FilterSet = node.get("/filters").await;
    set.releases
        .iter()
        .find(|r| r.name() == filter)
        .map(|r| r.manifest.version)
}

#[tokio::test]
async fn releases_are_fetched_served_and_kept_across_a_restart() {
    let host = FiltersStub::start().await;
    host.publish("slop", Tier::Block, 1, &["page:b.test/1", "domain:c.test"]);
    host.publish("useful", Tier::Label, 3, &["page:a.test/1"]);
    let subscriptions = [
        host.entry("slop", "block"),
        host.entry("useful", "favor"),
        host.entry("unreleased", "label"),
    ]
    .join(",");
    let dir = tempfile::tempdir().unwrap();
    let vars = [NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)];
    let node = Node::start_in(dir.path(), &vars).await;
    let set: FilterSet = node.get("/filters").await;
    assert!(set.releases.is_empty() && set.overrides.is_empty());

    node.poll().await;
    let set: FilterSet = node.get("/filters").await;
    assert_eq!(
        held(&set),
        [
            ("slop", Tier::Block, None, 1),
            ("useful", Tier::Label, Some(Role::Favor), 3)
        ]
    );
    let slop = host.filters.lock().unwrap()["slop"].clone();
    assert_eq!(bytes(&node, "/filters/slop/bloom").await, (200, slop.bloom));
    for path in [
        "/filters/unreleased/bloom",
        "/filters/unknown/bloom",
        "/filters/slop/manifest",
        "/filters/slop/hashes",
    ] {
        assert_eq!(bytes(&node, path).await.0, 404, "{path}");
    }
    assert!(dir.path().join("releases/slop/manifest.json").exists());
    node.stop().await;

    // The maintainer is gone; the restarted engine serves what it kept.
    host.filters.lock().unwrap().clear();
    let restarted = Node::start_in(dir.path(), &vars).await;
    restarted.poll().await;
    let kept: FilterSet = restarted.get("/filters").await;
    assert_eq!(
        (&kept.releases, &kept.overrides),
        (&set.releases, &set.overrides)
    );
    // Kept releases are not taken anew, and the events are memory only.
    assert_eq!(set.events.len(), 2);
    assert!(kept.events.is_empty());
    let useful = bytes(&restarted, "/filters/useful/bloom").await;
    assert_eq!(useful.0, 200);
}

#[tokio::test]
async fn each_release_taken_is_one_event_and_the_latest_events_are_kept() {
    let host = FiltersStub::start().await;
    let ids = ["page:b.test/1"];
    host.publish("slop", Tier::Block, 1, &ids);
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    let events = async || -> Vec<FilterEvent> {
        let set: FilterSet = node.get("/filters").await;
        set.events
    };
    let started = peers::unix_now();
    node.poll().await;
    // The same version again, and a refused older one: no event.
    node.poll().await;
    host.publish("slop", Tier::Block, 2, &ids);
    node.poll().await;
    host.publish("slop", Tier::Block, 1, &ids);
    node.poll().await;
    let taken = events().await;
    let seen: Vec<(FilterEventKind, &str, &str)> = taken
        .iter()
        .map(|e| (e.kind, e.filter.as_str(), e.subject.as_str()))
        .collect();
    let release = FilterEventKind::Release;
    assert_eq!(seen, [(release, "slop", "1"), (release, "slop", "2")]);
    assert!(
        taken
            .iter()
            .all(|e| (started..=peers::unix_now()).contains(&e.at))
    );

    let last = FILTER_EVENTS as u64 + 4;
    for version in 3..=last {
        host.publish("slop", Tier::Block, version, &ids);
        node.poll().await;
    }
    let versions: Vec<u64> = events()
        .await
        .iter()
        .map(|e| e.subject.parse().unwrap())
        .collect();
    assert_eq!(
        versions,
        (last - FILTER_EVENTS as u64 + 1..=last).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn refused_releases_leave_the_previous_one_in_use() {
    let host = FiltersStub::start().await;
    let ids = ["page:b.test/1"];
    host.publish("slop", Tier::Block, 5, &ids);
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    node.poll().await;
    assert_eq!(version(&node, "slop").await, Some(5));

    let later = peers::unix_now() + 3600;
    let mut tampered = release(&host.key, "slop", Tier::Block, 6, later, &ids);
    tampered.bloom[0] ^= 1;
    for (what, served) in [
        (
            "rollback",
            release(&host.key, "slop", Tier::Block, 4, later, &ids),
        ),
        (
            "expired",
            release(
                &host.key,
                "slop",
                Tier::Block,
                6,
                peers::unix_now() - 1,
                &ids,
            ),
        ),
        (
            "another key",
            release(&random_key(), "slop", Tier::Block, 6, later, &ids),
        ),
        ("tampered", tampered),
    ] {
        host.serve("slop", served);
        node.poll().await;
        assert_eq!(version(&node, "slop").await, Some(5), "{what}");
    }
    host.publish("slop", Tier::Block, 6, &ids);
    node.poll().await;
    assert_eq!(version(&node, "slop").await, Some(6));

    // A label release over `MYRIAD_LABEL_TIER_MAX_BYTES`: ten entries at 10⁻⁶ take 36 bytes.
    host.publish("useful", Tier::Label, 1, &["page:a.test/1"]);
    let subscriptions = host.entry("useful", "favor");
    let capped = Node::start(&[
        NO_INDEX,
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_LABEL_TIER_MAX_BYTES", "30"),
    ])
    .await;
    capped.poll().await;
    assert_eq!(version(&capped, "useful").await, None);
    let uncapped = Node::start(&[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)]).await;
    uncapped.poll().await;
    assert_eq!(version(&uncapped, "useful").await, Some(1));
}

#[tokio::test]
async fn an_expired_held_release_is_warned_about_once_while_it_lasts() {
    let host = FiltersStub::start().await;
    let expired = release(
        &host.key,
        "slop",
        Tier::Block,
        1,
        peers::unix_now() - 1,
        &["page:b.test/1"],
    );
    host.serve("slop", expired.clone());
    host.publish("useful", Tier::Label, 1, &["page:a.test/1"]);
    // Kept from earlier, when it was current.
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("releases/slop");
    std::fs::create_dir_all(&kept).unwrap();
    for (name, bytes) in [
        ("manifest.json", &expired.manifest),
        ("bloom", &expired.bloom),
    ] {
        std::fs::write(kept.join(name), bytes).unwrap();
    }
    let subscriptions = [host.entry("slop", "block"), host.entry("useful", "favor")].join(",");
    let node = Node::start_in(
        dir.path(),
        &[NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions)],
    )
    .await;

    // Thread-local, so only this test's polls land here (the runtime has one thread).
    Capture::global();
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    node.poll().await;
    node.poll().await;
    drop(guard);

    let logs = capture.text();
    let warnings: Vec<&str> = logs
        .lines()
        .filter(|line| line.contains("held release has expired"))
        .collect();
    assert_eq!(warnings.len(), 1, "once, not once per poll: {logs}");
    for line in warnings {
        assert!(
            line.contains(" WARN ") && line.contains("filter slop:"),
            "{line}"
        );
        // The source stays the caller's module, not the helper's.
        assert!(
            line.contains("engine::filters::poll:") && !line.contains("common::outage"),
            "{line}"
        );
        assert!(!line.contains("b.test"), "{line}");
    }
    assert_eq!(version(&node, "slop").await, Some(1), "still in use");
    assert_eq!(version(&node, "useful").await, Some(1));
}

/// Labels by URL, sorted by URL.
fn labels(response: &SearchResponse) -> Vec<(&str, Vec<&str>)> {
    let mut labels: Vec<(&str, Vec<&str>)> = response
        .results
        .iter()
        .map(|r| {
            let labels = r.labels.iter().map(String::as_str).collect();
            (r.url.as_str(), labels)
        })
        .collect();
    labels.sort();
    labels
}

fn at(url: &str) -> SearchResult {
    SearchResult {
        url: url.into(),
        ..SearchResult::default()
    }
}

#[tokio::test]
async fn labels_come_from_every_filter_but_block_filters_after_overrides_and_the_denylist() {
    let host = FiltersStub::start().await;
    host.publish(
        "transphobic",
        Tier::Label,
        1,
        &[
            "page:news.test/1",
            "domain:hate.test",
            "domain:twitter.com",
            "page:twitter.com/someone",
        ],
    );
    host.publish("facts", Tier::Label, 1, &["page:news.test/1"]);
    host.publish("useful", Tier::Label, 1, &["page:news.test/2"]);
    host.publish("stance", Tier::Label, 1, &["page:dis.test/1"]);
    host.publish("slop", Tier::Block, 1, &["page:dis.test/1"]);
    let subscriptions = [
        host.entry("transphobic", "label"),
        host.entry("facts", "label"),
        host.entry("useful", "favor"),
        host.entry("stance", "disfavor"),
        host.entry("slop", "block"),
    ]
    .join(",");
    let local = IndexStub::start(
        [
            "http://news.test/1",
            "http://news.test/2",
            "http://dis.test/1",
            "http://hate.test/9",
            "http://twitter.com/other",
            "http://twitter.com/someone",
            "http://plain.test/1",
        ]
        .map(at)
        .to_vec(),
    )
    .await;
    let peer_index = IndexStub::start(vec![at("http://www.hate.test/3")]).await;
    let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
    let peers = peer.entry("high", true);
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        ("MYRIAD_PEERS", &peers),
        // The default 800 ms peer deadline can pass on a loaded machine and drop the peer's page.
        ("MYRIAD_PEER_TIMEOUT_MS", "10000"),
        ("MYRIAD_FEDERATION_TIMEOUT_MS", "10000"),
    ])
    .await;
    node.poll().await;

    let response = node.search("q=x").await;
    assert_eq!(
        labels(&response),
        [
            // A filter favored or disfavored by default shows as any label does; a block filter
            // never does.
            ("http://dis.test/1", vec!["stance"]),
            ("http://hate.test/9", vec!["transphobic"]),
            ("http://news.test/1", vec!["transphobic", "facts"]),
            ("http://news.test/2", vec!["useful"]),
            ("http://plain.test/1", vec![]),
            // The domain twitter.com is unlabelable; its single pages are not.
            ("http://twitter.com/other", vec![]),
            ("http://twitter.com/someone", vec!["transphobic"]),
            ("http://www.hate.test/3", vec!["transphobic"]),
        ]
    );

    // Local overrides beat the filters, both ways.
    for (url, action) in [
        ("http://news.test/1", "does_not_belong"),
        ("http://plain.test/1", "belongs"),
    ] {
        let body = json!({
            "url": url, "filter":"transphobic", "action": action, "visitor": "visitor-aaaaaaaaaaaa",
        });
        assert_eq!(node.post("/tags", body).await.status(), 200);
    }
    let response = node.search("q=x").await;
    let labelled: Vec<(&str, Vec<&str>)> = labels(&response)
        .into_iter()
        .filter(|(url, _)| url.contains("news.test/1") || url.contains("plain"))
        .collect();
    assert_eq!(
        labelled,
        [
            ("http://news.test/1", vec!["facts"]),
            ("http://plain.test/1", vec!["transphobic"]),
        ]
    );
}

fn find<'a>(response: &'a SearchResponse, url: &str) -> Option<&'a SearchResult> {
    response
        .results
        .iter()
        .chain(&response.low_trust)
        .find(|r| r.url == url)
}

#[tokio::test]
async fn peer_results_are_screened_by_block_filters_and_the_allowlist() {
    let host = FiltersStub::start().await;
    host.publish(
        "slop",
        Tier::Block,
        1,
        &["page:b.test/1", "domain:c.test", "page:local.test/1"],
    );
    let high_index = IndexStub::start(vec![at("http://b.test/1"), at("http://b.test/2")]).await;
    let high = Node::start(&[("MYRIAD_INDEX_URL", &high_index.url)]).await;
    let low_index = IndexStub::start(vec![
        at("http://c.test/5"),
        at("http://www.c.test/6"),
        at("http://d.test/1"),
    ])
    .await;
    let low = Node::start(&[("MYRIAD_INDEX_URL", &low_index.url)]).await;
    let local = IndexStub::start(vec![at("http://local.test/1")]).await;
    let peers = [high.entry("high", true), low.entry("low", true)].join(",");
    let subscriptions = host.entry("slop", "block");
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &local.url),
        ("MYRIAD_PEERS", &peers),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
        // The default 800 ms peer deadline can pass on a loaded machine and drop a peer's pages.
        ("MYRIAD_PEER_TIMEOUT_MS", "10000"),
        ("MYRIAD_FEDERATION_TIMEOUT_MS", "10000"),
    ])
    .await;
    node.poll().await;

    let query = "q=x&low_trust=on&limit=100";
    let response = node.search(query).await;
    let blocked = |response: &SearchResponse, url: &str| find(response, url).map(|r| r.blocked);
    assert_eq!(blocked(&response, "http://b.test/1"), Some(true));
    assert_eq!(blocked(&response, "http://b.test/2"), Some(false));
    assert_eq!(blocked(&response, "http://c.test/5"), None, "dropped");
    assert_eq!(blocked(&response, "http://www.c.test/6"), None, "dropped");
    assert_eq!(blocked(&response, "http://d.test/1"), Some(false));
    // Blocking of local pages happens at crawl time, not here.
    assert_eq!(blocked(&response, "http://local.test/1"), Some(false));
    let weights: Vec<f64> = node
        .engine
        .runtime
        .lock()
        .unwrap()
        .iter()
        .map(|peer| peer.weight)
        .collect();
    assert_eq!(weights, [1.0, 0.5], "screening changes no weight");

    // Allowlisted pages show without the badge, also from cached answers.
    for url in ["http://b.test/1", "http://c.test/5"] {
        let response = node.post("/allowlist", json!({ "url": url })).await;
        assert_eq!(response.status(), 204);
    }
    // A local override on the block filter badges a page no release holds.
    let body = json!({
        "url": "http://b.test/2", "filter":"slop", "action": "belongs", "visitor": "visitor-aaaaaaaaaaaa",
    });
    assert_eq!(node.post("/tags", body).await.status(), 200);
    let response = node.search(query).await;
    assert_eq!(blocked(&response, "http://b.test/1"), Some(false));
    assert_eq!(blocked(&response, "http://c.test/5"), Some(false));
    assert_eq!(blocked(&response, "http://www.c.test/6"), None);
    assert_eq!(blocked(&response, "http://b.test/2"), Some(true));
    assert_eq!(
        high_index
            .searches
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "answered from the cache"
    );
    let status = node
        .post("/allowlist", json!({ "url": "not a url" }))
        .await
        .status();
    assert_eq!(status, 400);
}

/// `(filter, source)` of the node's `GET /filters/subscribed`.
async fn sources(node: &Node) -> Vec<(String, String)> {
    let subscribed: serde_json::Value = node.get("/filters/subscribed").await;
    let entries = subscribed.as_array().unwrap().iter();
    entries
        .map(|l| {
            let text = |field: &str| l[field].as_str().unwrap().to_owned();
            (text("filter"), text("source"))
        })
        .collect()
}

fn pair(filter: &str, source: &str) -> (String, String) {
    (filter.into(), source.into())
}

#[tokio::test]
async fn labels_a_host_adds_are_followed_with_their_releases_and_kept_across_a_restart() {
    let host = FiltersStub::start().await;
    host.publish("slop", Tier::Block, 1, &[]);
    host.publish("trans", Tier::Label, 2, &["page:t.test/1"]);
    host.publish("fav", Tier::Label, 1, &[]);
    let dir = tempfile::tempdir().unwrap();
    let vars = [
        NO_INDEX,
        ("MYRIAD_SUBSCRIPTIONS", &host.entry("slop", "block")),
    ];
    let node = Node::start_in(dir.path(), &vars).await;
    node.poll().await;
    assert_eq!(
        sources(&node).await,
        [pair("slop", "config")],
        "no index yet"
    );

    // Labels only: never a block filter the host adds (D0058).
    host.index(&[
        ("slop", Tier::Block),
        ("trans", Tier::Label),
        ("other-block", Tier::Block),
    ]);
    node.poll().await;
    assert_eq!(
        sources(&node).await,
        [pair("slop", "config"), pair("trans", "host")]
    );
    assert_eq!(
        version(&node, "trans").await,
        Some(2),
        "its release is taken"
    );
    // Choosable per search like a configured label.
    let subscriptions = node.engine.subscriptions();
    assert!(choice(&subscriptions, Some("trans"), None).is_ok());
    node.stop().await;

    // A restart keeps it, with its release, before any poll.
    let node = Node::start_in(dir.path(), &vars).await;
    assert_eq!(
        sources(&node).await,
        [pair("slop", "config"), pair("trans", "host")]
    );
    assert_eq!(version(&node, "trans").await, Some(2));
}

#[tokio::test]
async fn a_label_its_host_retires_goes_when_its_release_expires() {
    let host = FiltersStub::start().await;
    // Whole seconds, so at least 5 s before expiry: the polls below fit even under a loaded
    // parallel run, which a 2 s margin (1 s after rounding) did not.
    let soon = peers::unix_now() + 6;
    host.serve(
        "trans",
        release(&host.key, "trans", Tier::Label, 1, soon, &[]),
    );
    host.index(&[("trans", Tier::Label)]);
    let vars = [
        NO_INDEX,
        ("MYRIAD_SUBSCRIPTIONS", &host.entry("slop", "block")),
    ];
    let node = Node::start(&vars).await;
    node.poll().await;
    assert_eq!(version(&node, "trans").await, Some(1));

    host.index(&[]);
    node.poll().await;
    assert_eq!(
        version(&node, "trans").await,
        Some(1),
        "served until it expires"
    );
    // Polled until it goes, which must not be before the expiry.
    let deadline = soon + 10;
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        node.poll().await;
        if sources(&node).await == [pair("slop", "config")] {
            assert!(
                peers::unix_now() >= soon,
                "dropped before its release expired"
            );
            break;
        }
        assert!(
            peers::unix_now() < deadline,
            "still followed 10 s after expiry"
        );
    }
    let kept = common::store::read(&node.engine.config.data_dir.join("followed-filters.json"));
    assert_eq!(
        String::from_utf8(kept.unwrap().unwrap()).unwrap().trim(),
        "[]"
    );
}

#[tokio::test]
async fn excluded_labels_are_never_followed_and_the_filter_cap_holds() {
    let host = FiltersStub::start().await;
    let key = signing::encode_key(&host.key.verifying_key());
    let label = |name| (name, Tier::Label);
    host.index(&[label("a"), label("b"), label("c"), label("d"), label("e")]);
    let excluded = format!("a, {key}/b");
    let node = Node::start(&[
        NO_INDEX,
        ("MYRIAD_SUBSCRIPTIONS", &host.entry("slop", "block")),
        ("MYRIAD_EXCLUDED_LABELS", &excluded),
        ("MYRIAD_MAX_FILTERS", "3"),
    ])
    .await;
    node.poll().await;
    assert_eq!(
        sources(&node).await,
        [pair("slop", "config"), pair("c", "host"), pair("d", "host")]
    );
}

#[tokio::test]
async fn a_followed_label_of_a_taken_name_gets_a_local_name() {
    let (first, second) = (FiltersStub::start().await, FiltersStub::start().await);
    first.publish("trans", Tier::Label, 1, &[]);
    second.publish("trans", Tier::Label, 3, &[]);
    second.index(&[("trans", Tier::Label)]);
    let subscriptions = [first.entry("trans", "label"), second.entry("slop", "block")];
    let dir = tempfile::tempdir().unwrap();
    let vars = [NO_INDEX, ("MYRIAD_SUBSCRIPTIONS", &subscriptions.join(","))];
    let node = Node::start_in(dir.path(), &vars).await;
    node.poll().await;
    let key = signing::encode_key(&second.key.verifying_key());
    let local = format!("trans@{}", &key[..8]);
    assert_eq!(
        sources(&node).await,
        [
            pair("trans", "config"),
            pair("slop", "config"),
            pair(&local, "host")
        ]
    );
    assert_eq!(version(&node, &local).await, Some(3));
    assert_eq!(version(&node, "trans").await, Some(1));
    node.stop().await;
    // Kept under the same local name after a restart.
    let node = Node::start_in(dir.path(), &vars).await;
    assert_eq!(version(&node, &local).await, Some(3));
}

fn key_text(host: &FiltersStub) -> String {
    signing::encode_key(&host.key.verifying_key())
}

/// A root node (its key in `dir`, kept across restarts) subscribed to `host`'s `slop` block
/// filter, with a silence of 3600 s.
async fn root_following(dir: &std::path::Path, host: &FiltersStub) -> Node {
    let key = signing::load_or_create(&dir.join("node.key")).unwrap();
    let own = format!(
        "http://127.0.0.1:1 {}",
        signing::encode_key(&key.verifying_key())
    );
    let block = host.entry("slop", "block");
    let vars = [
        NO_INDEX,
        ("MYRIAD_ROOT", own.as_str()),
        ("MYRIAD_SUBSCRIPTIONS", &block),
        ("MYRIAD_HOLDER_SILENCE_SECS", "3600"),
    ];
    Node::start_in(dir, &vars).await
}

#[tokio::test]
async fn without_holder_json_a_restart_takes_the_kept_release_of_a_holder_of_the_order() {
    let (strong, pi) = (FiltersStub::start().await, FiltersStub::start().await);
    strong.publish("slop", Tier::Block, 7, &[]);
    pi.publish("slop", Tier::Block, 3, &[]);
    let dir = tempfile::tempdir().unwrap();
    let root = root_following(dir.path(), &strong).await;
    let (strong_key, pi_key) = (key_text(&strong), key_text(&pi));
    let order = [
        (strong_key.as_str(), strong.url.as_str()),
        (pi_key.as_str(), pi.url.as_str()),
    ];
    crate::community::delegate(&root.engine.config, "slop", &order, &[]).unwrap();
    root.poll().await;
    assert_eq!(version(&root, "slop").await, Some(7));
    // The first holder goes silent for good; the second's release is taken and kept.
    strong.filters.lock().unwrap().remove("slop");
    root.poll().await;
    age_silence(&root.engine, 3600);
    root.poll().await;
    root.poll().await;
    assert_eq!(version(&root, "slop").await, Some(3));
    drop(root);

    // The followed holder is lost (no holder.json); the kept release is the second holder's,
    // which the first holder's key does not verify: it is taken from the order, not dropped.
    let holder_file = dir.path().join("releases/slop/holder.json");
    common::store::remove(&holder_file).unwrap();
    let restarted = root_following(dir.path(), &strong).await;
    assert_eq!(version(&restarted, "slop").await, None, "not loaded yet");
    restarted.poll().await;
    assert_eq!(version(&restarted, "slop").await, Some(3));
    let holders: Vec<Holder> = restarted.get("/filters/holders").await;
    let slop = holders.iter().find(|h| h.filter == "slop").unwrap();
    assert_eq!(slop.rank, Some(0), "holder 1 is followed again");
    assert!(slop.inherited, "until holder 1 answers");
    drop(restarted);

    // A kept release signed by no holder of the order is not taken.
    let _ = common::store::remove(&holder_file);
    let restarted = root_following(dir.path(), &strong).await;
    let only_strong = [(strong_key.as_str(), strong.url.as_str())];
    crate::community::delegate(&restarted.engine.config, "slop", &only_strong, &[]).unwrap();
    restarted.poll().await;
    assert_eq!(version(&restarted, "slop").await, None);
}

#[tokio::test]
async fn queued_tags_of_a_block_filter_go_to_the_holder_followed_after_two_order_changes() {
    let (first, strong, pi) = (
        FiltersStub::start().await,
        FiltersStub::start().await,
        FiltersStub::start().await,
    );
    for host in [&strong, &pi] {
        host.publish("slop", Tier::Block, 3, &[]);
    }
    let dir = tempfile::tempdir().unwrap();
    let root = root_following(dir.path(), &strong).await;
    let (strong_key, pi_key) = (key_text(&strong), key_text(&pi));
    let order = [
        (strong_key.as_str(), strong.url.as_str()),
        (pi_key.as_str(), pi.url.as_str()),
    ];
    crate::community::delegate(&root.engine.config, "slop", &order, &[]).unwrap();
    // Queued for a holder that is in neither the order now nor was the subscription's: two
    // changes of order happened between two polls.
    let queued = |filter: &str, url: &str, consented: &[&str]| {
        json!({
            "tags": [{
                "id": "page:news.test/1", "filter": filter, "direction": "belongs", "day": 1,
                "send_at": 1, "url": url, "key": key_text(&first),
            }],
            "consented": consented,
        })
    };
    let gone = format!("{}/filters/slop", first.url);
    let elsewhere = format!("{}/filters/other", first.url);
    let local = json!({
        "queues": {
            "visitor:a": queued("slop", &gone, &[strong.url.as_str()]),
            "visitor:b": queued("slop", &gone, &[]),
            "visitor:c": queued("other", &elsewhere, &[]),
        }
    });
    *root.engine.local.lock().unwrap() = serde_json::from_value(local).unwrap();
    root.poll().await;
    let local = root.engine.local.lock().unwrap();
    let ours = format!("{}/filters/slop", strong.url);
    for (caller, due) in [("visitor:a", Some(1)), ("visitor:b", None)] {
        let tag = &local.queues[caller].tags[0];
        assert_eq!(tag.url.as_deref(), Some(ours.as_str()), "{caller}");
        assert_eq!(tag.key.as_deref(), Some(strong_key.as_str()), "{caller}");
        assert_eq!(tag.send_at, due, "{caller}");
    }
    let other = &local.queues["visitor:c"].tags[0];
    assert_eq!(
        other.url.as_deref(),
        Some(elsewhere.as_str()),
        "another filter"
    );
}

const DEAD: &str = "http://127.0.0.1:1";

/// A root following `slop` that has moved to the second holder of its order (release version 3,
/// `holder.json` naming it) and been stopped; the two holders' keys come with it.
async fn moved_to_the_second_holder(dir: &std::path::Path) -> (Node, String, String) {
    let (strong, pi) = (FiltersStub::start().await, FiltersStub::start().await);
    strong.publish("slop", Tier::Block, 7, &[]);
    pi.publish("slop", Tier::Block, 3, &[]);
    let root = root_following(dir, &strong).await;
    let (strong_key, pi_key) = (key_text(&strong), key_text(&pi));
    let order = [
        (strong_key.as_str(), strong.url.as_str()),
        (pi_key.as_str(), pi.url.as_str()),
    ];
    crate::community::delegate(&root.engine.config, "slop", &order, &[]).unwrap();
    root.poll().await;
    assert_eq!(version(&root, "slop").await, Some(7));
    strong.filters.lock().unwrap().remove("slop");
    root.poll().await;
    age_silence(&root.engine, 3600);
    root.poll().await;
    root.poll().await;
    assert_eq!(version(&root, "slop").await, Some(3));
    (root, strong_key, pi_key)
}

/// Starts a root on `dir` and polls once with `bad signature` warnings captured; returns the
/// node and the log lines of the start and the poll.
async fn restart_logging(dir: &std::path::Path, host: &FiltersStub) -> (Node, String) {
    Capture::global();
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    let node = root_following(dir, host).await;
    node.poll().await;
    drop(guard);
    let logs = capture.text();
    (node, logs)
}

#[tokio::test]
async fn after_a_move_a_restart_with_both_holders_down_still_holds_the_second_holders_release() {
    let dir = tempfile::tempdir().unwrap();
    let (root, strong_key, pi_key) = moved_to_the_second_holder(dir.path()).await;
    let dead = [(strong_key.as_str(), DEAD), (pi_key.as_str(), DEAD)];
    crate::community::delegate(&root.engine.config, "slop", &dead, &[]).unwrap();
    drop(root);

    let unused = FiltersStub::start().await;
    let (restarted, logs) = restart_logging(dir.path(), &unused).await;
    assert_eq!(version(&restarted, "slop").await, Some(3), "{logs}");
    assert!(!logs.contains("bad signature"), "{logs}");
    let holders: Vec<Holder> = restarted.get("/filters/holders").await;
    assert_eq!(holders[0].version, Some(3));
}

#[tokio::test]
async fn a_kept_release_signed_by_a_key_outside_the_order_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (root, strong_key, _) = moved_to_the_second_holder(dir.path()).await;
    // The order no longer names the holder `holder.json` and the file go by.
    let only_strong = [(strong_key.as_str(), DEAD)];
    crate::community::delegate(&root.engine.config, "slop", &only_strong, &[]).unwrap();
    drop(root);

    let unused = FiltersStub::start().await;
    let (restarted, _) = restart_logging(dir.path(), &unused).await;
    assert_eq!(version(&restarted, "slop").await, None);
}

#[tokio::test]
async fn a_kept_release_of_a_compromised_holder_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let (root, strong_key, pi_key) = moved_to_the_second_holder(dir.path()).await;
    let only_strong = [(strong_key.as_str(), DEAD)];
    crate::community::delegate(
        &root.engine.config,
        "slop",
        &only_strong,
        &[pi_key.as_str()],
    )
    .unwrap();
    drop(root);

    let unused = FiltersStub::start().await;
    let (restarted, _) = restart_logging(dir.path(), &unused).await;
    assert_eq!(version(&restarted, "slop").await, None);
}

#[tokio::test]
async fn a_wrong_holder_json_key_still_leaves_the_release_to_the_order() {
    let dir = tempfile::tempdir().unwrap();
    let (root, strong_key, pi_key) = moved_to_the_second_holder(dir.path()).await;
    let dead = [(strong_key.as_str(), DEAD), (pi_key.as_str(), DEAD)];
    crate::community::delegate(&root.engine.config, "slop", &dead, &[]).unwrap();
    drop(root);
    // The file says holder 1 followed, while holder 2 signed the release.
    let path = dir.path().join("releases/slop/holder.json");
    let mut holder: serde_json::Value = common::store::read_json(&path).unwrap().unwrap();
    holder["key"] = json!(strong_key);
    holder["url"] = json!(format!("{DEAD}/filters/slop"));
    common::store::write(&path, &serde_json::to_vec(&holder).unwrap()).unwrap();

    let unused = FiltersStub::start().await;
    let (restarted, _) = restart_logging(dir.path(), &unused).await;
    // Holder 1 is followed again; the order's holder 2 signed the file, so it is taken from the
    // order as a former holder's (inherited) and not otherwise.
    let holders: Vec<Holder> = restarted.get("/filters/holders").await;
    assert_eq!(holders[0].version, Some(3));
    assert!(holders[0].inherited);
}
