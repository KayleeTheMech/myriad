use std::sync::atomic::Ordering;
use std::time::Duration;

use ed25519_dalek::SigningKey;

use common::{FederationAnswer, FilterSet, FiltersReport, Tier};

use super::*;
use crate::filters::{Answers, Subscribed};
use crate::testutil::*;

/// Node B: the filters host's `useful` (favor) and `friendly` (label) configured and polled, the
/// host serving `extra` too, and `asker` a pinned high-trust peer.
struct B {
    node: Node,
    index: IndexStub,
    host: FiltersStub,
    asker: SigningKey,
}

async fn b_node(vars: &[(&str, &str)]) -> B {
    let host = FiltersStub::start().await;
    host.publish("useful", Tier::Label, 1, &["page:p.test/1"]);
    host.publish("friendly", Tier::Label, 1, &["page:p.test/2"]);
    host.publish("extra", Tier::Label, 1, &["page:p.test/3"]);
    let index = IndexStub::start(vec![page("p.test", 1)]).await;
    let asker = random_key();
    let subscriptions = format!(
        "{},{}",
        host.entry("useful", "favor"),
        host.entry("friendly", "label")
    );
    let peers = format!(
        "http://127.0.0.1:9 high {}",
        signing::encode_key(&asker.verifying_key())
    );
    let mut all = vec![
        ("MYRIAD_INDEX_URL", index.url.as_str()),
        ("MYRIAD_SUBSCRIPTIONS", subscriptions.as_str()),
        ("MYRIAD_PEERS", peers.as_str()),
        ("MYRIAD_RATE_PER_KEY", "100,100"),
    ];
    all.extend_from_slice(vars);
    let node = Node::start(&all).await;
    node.poll().await;
    B {
        node,
        index,
        host,
        asker,
    }
}

impl B {
    fn id(&self, filter: &str) -> FilterId {
        FilterId {
            key: signing::encode_key(&self.host.key.verifying_key()),
            filter: filter.into(),
        }
    }

    async fn ask_as(
        &self,
        signer: &SigningKey,
        favor: &[FilterId],
        disfavor: &[FilterId],
    ) -> FiltersReport {
        let named = SearchFilters {
            favor: favor.to_vec(),
            disfavor: disfavor.to_vec(),
        };
        let response = post_federation(&self.node, with_filters("q", named), Some(signer)).await;
        assert_eq!(response.status(), 200);
        let answer: FederationAnswer = response.json().await.unwrap();
        answer.filters.expect("a report when filters were named")
    }

    async fn ask(&self, favor: &[FilterId]) -> FiltersReport {
        self.ask_as(&self.asker, favor, &[]).await
    }

    fn fetched(&self) -> usize {
        self.host.fetched.load(Ordering::SeqCst)
    }

    async fn until_fetched(&self, id: &FilterId) {
        for _ in 0..200 {
            if !self
                .node
                .engine
                .peer_filters
                .lock()
                .unwrap()
                .in_flight
                .contains(id)
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("fetch of {} did not end", id.filter);
    }
}

fn applied(report: &FiltersReport) -> Vec<&str> {
    report.applied.iter().map(|id| id.filter.as_str()).collect()
}

fn skipped(report: &FiltersReport) -> Vec<(&str, SkipReason)> {
    let skipped = report.skipped.iter();
    skipped.map(|s| (s.id.filter.as_str(), s.reason)).collect()
}

fn choice(favor: &str, disfavor: &str) -> (Option<String>, Option<String>) {
    (Some(favor.into()), Some(disfavor.into()))
}

#[tokio::test]
async fn held_filters_are_applied_by_identity_instead_of_the_nodes_own_selections() {
    let b = b_node(&[]).await;
    let report = b
        .ask_as(&b.asker, &[b.id("friendly")], &[b.id("useful")])
        .await;
    assert_eq!(applied(&report), ["friendly", "useful"]);
    assert!(report.skipped.is_empty());
    assert_eq!(b.index.last_choice(), choice("friendly", "useful"));

    // Named but empty: B's own favor filter is off for this search.
    let report = b.ask(&[]).await;
    assert_eq!(report, FiltersReport::default());
    assert_eq!(b.index.last_choice(), choice("", ""));

    // Without filters the answer is as before: B's own selections, no report.
    let response = post_federation(&b.node, fresh("q"), Some(&b.asker)).await;
    let answer: FederationAnswer = response.json().await.unwrap();
    assert_eq!(answer.filters, None);
    assert_eq!(b.index.last_choice(), (None, None));

    // Held, and not yet taken by the index.
    b.index.unheld.lock().unwrap().push("friendly".into());
    let report = b.ask(&[b.id("friendly"), b.id("useful")]).await;
    assert_eq!(applied(&report), ["useful"]);
    assert_eq!(skipped(&report), [("friendly", SkipReason::NotInIndex)]);
    assert_eq!(b.fetched(), 4, "only the node's own poll fetched");
}

#[tokio::test]
async fn a_held_filter_the_index_lacks_is_not_in_index_even_while_the_fetch_limit_is_spent() {
    let b = b_node(&[]).await;
    b.index.unheld.lock().unwrap().push("friendly".into());
    // The one fetch token goes to an unheld filter; the held one is never a fetch.
    let report = b
        .ask(&[b.id("extra"), b.id("friendly"), b.id("other")])
        .await;
    assert_eq!(
        skipped(&report),
        [
            ("extra", SkipReason::Fetching),
            ("friendly", SkipReason::NotInIndex),
            ("other", SkipReason::RateLimit),
        ]
    );
}

#[tokio::test]
async fn a_second_hosts_filter_of_a_taken_name_is_found_by_its_key() {
    let (first, second) = (FiltersStub::start().await, FiltersStub::start().await);
    first.publish("useful", Tier::Label, 1, &[]);
    second.publish("useful", Tier::Label, 1, &[]);
    let index = IndexStub::start(vec![]).await;
    let subscriptions = format!(
        "{},{}",
        first.entry("useful", "favor"),
        second.entry("useful", "favor")
    );
    let node = Node::start(&[
        ("MYRIAD_INDEX_URL", &index.url),
        ("MYRIAD_SUBSCRIPTIONS", &subscriptions),
    ])
    .await;
    node.poll().await;
    let local = node.engine.filters.read().unwrap()[1].name.clone();
    assert!(local.starts_with("useful@"), "{local}");
    let id = FilterId {
        key: signing::encode_key(&second.key.verifying_key()),
        filter: "useful".into(),
    };
    let named = SearchFilters {
        favor: vec![id],
        disfavor: Vec::new(),
    };
    let response = post_federation(&node, with_filters("q", named), Some(&random_key())).await;
    let answer: FederationAnswer = response.json().await.unwrap();
    assert_eq!(applied(answer.filters.as_ref().unwrap()), ["useful"]);
    assert_eq!(index.last_choice(), choice(&local, ""));
}

#[tokio::test]
async fn a_key_without_a_trusted_origin_is_unknown_and_nothing_is_fetched() {
    let b = b_node(&[]).await;
    let before = b.fetched();
    let stranger = FilterId {
        key: signing::encode_key(&random_key().verifying_key()),
        filter: "useful".into(),
    };
    let report = b.ask(&[stranger]).await;
    assert_eq!(skipped(&report), [("useful", SkipReason::UnknownHost)]);
    assert_eq!(b.index.last_choice(), choice("", ""));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b.fetched(), before);
}

#[tokio::test]
async fn malformed_filters_are_400_after_admission() {
    let b = b_node(&[]).await;
    let refused = |favor: Vec<FilterId>, disfavor: Vec<FilterId>| {
        let body = with_filters("q", SearchFilters { favor, disfavor });
        async { post_federation(&b.node, body, Some(&b.asker)).await }
    };
    let id = |key: &str, filter: &str| FilterId {
        key: key.into(),
        filter: filter.into(),
    };
    let key = signing::encode_key(&b.host.key.verifying_key());
    let many: Vec<FilterId> = (0..=MAX_REQUEST_FILTERS)
        .map(|i| id(&key, &format!("l{i}")))
        .collect();
    for (what, favor, disfavor) in [
        ("over the limit", many, vec![]),
        ("not a key", vec![id("nokey", "useful")], vec![]),
        ("not a name", vec![id(&key, "Useful")], vec![]),
        ("a dotted name", vec![id(&key, "peer.x.useful")], vec![]),
        (
            "on both sides",
            vec![id(&key, "useful")],
            vec![id(&key, "useful")],
        ),
        (
            "twice",
            vec![id(&key, "useful"), id(&key, "useful")],
            vec![],
        ),
    ] {
        let response = refused(favor, disfavor).await;
        assert_eq!(response.status(), 400, "{what}");
        assert_eq!(response.text().await.unwrap(), "", "{what}");
    }
    assert_eq!(b.index.searches.load(Ordering::SeqCst), 0);
    // The most filters a request may name pass.
    let most: Vec<FilterId> = (0..MAX_REQUEST_FILTERS)
        .map(|i| id(&key, &format!("{i}{}", "x".repeat(60))))
        .collect();
    let report = b.ask_as(&random_key(), &most, &[]).await;
    assert_eq!(report.skipped.len(), MAX_REQUEST_FILTERS);
}

#[tokio::test]
async fn a_filter_not_held_is_fetched_in_the_background_and_one_more_waits_for_the_limit() {
    let b = b_node(&[]).await;
    let before = b.fetched();
    let extra = b.id("extra");
    let report = b.ask(std::slice::from_ref(&extra)).await;
    assert_eq!(skipped(&report), [("extra", SkipReason::Fetching)]);
    // One new fetch per 20 s, node-wide.
    let report = b.ask(&[b.id("other")]).await;
    assert_eq!(skipped(&report), [("other", SkipReason::RateLimit)]);
    b.until_fetched(&extra).await;
    assert_eq!(b.fetched(), before + 2, "manifest and Bloom file, once");

    let name = cache_name(&extra);
    b.index.unheld.lock().unwrap().push(name.clone());
    let report = b.ask(std::slice::from_ref(&extra)).await;
    assert_eq!(skipped(&report), [("extra", SkipReason::NotInIndex)]);
    b.index.unheld.lock().unwrap().clear();
    let report = b.ask(std::slice::from_ref(&extra)).await;
    assert_eq!(applied(&report), ["extra"]);
    assert_eq!(b.index.last_choice(), choice(&name, ""));
    assert_eq!(b.fetched(), before + 2);
}

#[tokio::test]
async fn a_cached_filter_older_than_the_poll_interval_stays_applied_while_it_is_fetched_again() {
    let b = b_node(&[
        ("MYRIAD_PEER_FILTER_FETCH_SECS", "1"),
        ("MYRIAD_SUBSCRIPTION_POLL_SECS", "1"),
    ])
    .await;
    let extra = b.id("extra");
    b.ask(std::slice::from_ref(&extra)).await;
    b.until_fetched(&extra).await;
    b.host.publish("extra", Tier::Label, 2, &["page:p.test/4"]);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let report = b.ask(std::slice::from_ref(&extra)).await;
    assert_eq!(applied(&report), ["extra"], "the held copy meanwhile");
    b.until_fetched(&extra).await;
    let held = held(&b.node.engine);
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].1.version(), 2);
}

#[tokio::test]
async fn a_refresh_of_a_cached_filter_takes_the_token_before_a_new_filter_named_after_it() {
    let b = b_node(&[
        ("MYRIAD_PEER_FILTER_FETCH_SECS", "2"),
        ("MYRIAD_SUBSCRIPTION_POLL_SECS", "1"),
    ])
    .await;
    let extra = b.id("extra");
    b.ask(std::slice::from_ref(&extra)).await;
    b.until_fetched(&extra).await;
    tokio::time::sleep(Duration::from_millis(2100)).await;
    // The token is back and the copy is older than the poll interval: the refresh takes it.
    let report = b.ask(&[extra.clone(), b.id("other")]).await;
    assert_eq!(applied(&report), ["extra"]);
    assert_eq!(skipped(&report), [("other", SkipReason::RateLimit)]);
}

#[tokio::test]
async fn a_failed_fetch_uses_the_token_and_is_not_tried_again_for_ten_minutes() {
    let b = b_node(&[("MYRIAD_PEER_FILTER_FETCH_SECS", "1")]).await;
    let before = b.fetched();
    let missing = b.id("missing");
    let report = b.ask(std::slice::from_ref(&missing)).await;
    assert_eq!(skipped(&report), [("missing", SkipReason::Fetching)]);
    b.until_fetched(&missing).await;
    assert_eq!(b.fetched(), before + 1, "the manifest's 404");
    // The failure used the token: another filter right after it waits for the limiter.
    let report = b.ask(&[b.id("extra")]).await;
    assert_eq!(skipped(&report), [("extra", SkipReason::RateLimit)]);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let report = b.ask(std::slice::from_ref(&missing)).await;
    assert_eq!(skipped(&report), [("missing", SkipReason::FetchFailed)]);
    assert_eq!(b.fetched(), before + 1);
}

#[tokio::test]
async fn a_block_release_another_keys_signature_and_an_oversize_release_fail() {
    let b = b_node(&[
        ("MYRIAD_PEER_FILTER_FETCH_SECS", "1"),
        ("MYRIAD_LABEL_TIER_MAX_BYTES", "1000"),
    ])
    .await;
    b.host.publish("blocky", Tier::Block, 1, &["page:p.test/9"]);
    let expires = unix_now() + 3600;
    let forged = release(&random_key(), "forged", Tier::Label, 1, expires, &[]);
    b.host.serve("forged", forged);
    let ids: Vec<String> = (0..2000).map(|i| format!("page:p.test/{i}")).collect();
    let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
    b.host.publish("huge", Tier::Label, 1, &ids);
    for name in ["blocky", "forged", "huge"] {
        let id = b.id(name);
        let report = b.ask(std::slice::from_ref(&id)).await;
        assert_eq!(skipped(&report), [(name, SkipReason::Fetching)], "{name}");
        b.until_fetched(&id).await;
        let report = b.ask(std::slice::from_ref(&id)).await;
        assert_eq!(
            skipped(&report),
            [(name, SkipReason::FetchFailed)],
            "{name}"
        );
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
    assert!(held(&b.node.engine).is_empty());
}

#[tokio::test]
async fn a_signer_not_high_trust_gets_the_nodes_own_filters_only() {
    let b = b_node(&[]).await;
    let before = b.fetched();
    let stranger = random_key();
    let unknown = FilterId {
        key: signing::encode_key(&random_key().verifying_key()),
        filter: "useful".into(),
    };
    let report = b
        .ask_as(&stranger, &[b.id("useful"), b.id("extra"), unknown], &[])
        .await;
    assert_eq!(applied(&report), ["useful"]);
    let not_held = [
        ("extra", SkipReason::NotHeld),
        ("useful", SkipReason::NotHeld),
    ];
    assert_eq!(skipped(&report), not_held);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b.fetched(), before);
    // The limiter's token is still there for a high-trust peer.
    let extra = b.id("extra");
    let report = b.ask(std::slice::from_ref(&extra)).await;
    assert_eq!(skipped(&report), [("extra", SkipReason::Fetching)]);
    b.until_fetched(&extra).await;
    assert_eq!(
        applied(&b.ask(std::slice::from_ref(&extra)).await),
        ["extra"]
    );
    // What high-trust peers' searches named is not told to others.
    let report = b.ask_as(&stranger, std::slice::from_ref(&extra), &[]).await;
    assert_eq!(skipped(&report), [("extra", SkipReason::NotHeld)]);
}

#[tokio::test]
async fn the_least_recently_used_filter_goes_and_leaves_the_filter_set() {
    let b = b_node(&[
        ("MYRIAD_PEER_FILTER_FETCH_SECS", "1"),
        ("MYRIAD_PEER_FILTERS_MAX", "2"),
    ])
    .await;
    for name in ["l1", "l2", "l3"] {
        b.host.publish(name, Tier::Label, 1, &[]);
    }
    let fetch = async |name: &str| {
        let id = b.id(name);
        assert_eq!(
            skipped(&b.ask(std::slice::from_ref(&id)).await),
            [(name, SkipReason::Fetching)]
        );
        b.until_fetched(&id).await;
        tokio::time::sleep(Duration::from_millis(1100)).await;
    };
    fetch("l1").await;
    fetch("l2").await;
    // l1 used after l2 was fetched: l2 is the least recently used.
    assert_eq!(applied(&b.ask(&[b.id("l1")]).await), ["l1"]);
    fetch("l3").await;
    let mut names: Vec<String> = held(&b.node.engine).into_iter().map(|(n, _)| n).collect();
    names.sort();
    assert_eq!(names, [cache_name(&b.id("l1")), cache_name(&b.id("l3"))]);
    let set: FilterSet = b.node.get("/filters").await;
    let listed: Vec<&str> = set.releases.iter().map(|r| r.name()).collect();
    assert!(
        !listed.contains(&cache_name(&b.id("l2")).as_str()),
        "{listed:?}"
    );
}

#[tokio::test]
async fn a_users_filter_held_from_a_trusted_origin_is_copied_without_a_fetch_and_served_to_the_index()
 {
    let b = b_node(&[]).await;
    let entry = format!(
        "{}/filters/extra {} label",
        b.host.url,
        signing::encode_key(&b.host.key.verifying_key())
    );
    let s = subscription::parse_subscriptions(&entry).unwrap().remove(0);
    let http = reqwest::Client::new();
    let release = subscription::fetch(&http, &s, None, unix_now(), 2_000_000)
        .await
        .unwrap()
        .unwrap();
    let bytes = release.bloom.bloom_bytes().to_vec();
    b.node
        .engine
        .user_filters
        .write()
        .unwrap()
        .push(Subscribed {
            subscription: s,
            name: "extra".into(),
            release: Some(Arc::new(release)),
            from_host: false,
            answers: Answers::default(),
            inherited: false,
        });
    let before = b.fetched();
    // Nothing is fetched, and the fetch limiter's token stays.
    let report = b.ask(&[b.id("extra")]).await;
    assert_eq!(applied(&report), ["extra"]);
    assert_eq!(b.fetched(), before);
    let report = b.ask(&[b.id("other")]).await;
    assert_eq!(skipped(&report), [("other", SkipReason::Fetching)]);

    // In `/filters` as a label filter without a default role under its cache name, never as
    // index terms.
    let name = cache_name(&b.id("extra"));
    let set: FilterSet = b.node.get("/filters").await;
    let cached = set.releases.iter().find(|r| r.name() == name).unwrap();
    assert_eq!(
        (cached.manifest.tier, cached.default_role),
        (Tier::Label, None)
    );
    assert_eq!(cached.manifest.filter, "extra");
    assert!(!cached.in_index && cached.term().is_none());
    let served = reqwest::get(format!("{}/filters/{name}/bloom", b.node.user))
        .await
        .unwrap();
    assert_eq!(served.status(), 200);
    assert_eq!(served.bytes().await.unwrap().to_vec(), bytes);
}
