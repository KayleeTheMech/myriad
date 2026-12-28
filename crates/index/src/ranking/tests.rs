use axum::routing::get;
use axum::{Json, Router};

use common::{FilterSet, LocalOverride, Role, SubscribedRelease};

use super::*;
use crate::testutil::{release, spawn_engine, take};

fn defaults() -> Ranking {
    Ranking::from_env(|_| None).unwrap()
}

fn overrides(entries: &[(&str, &str, TagDirection)]) -> Vec<LocalOverride> {
    entries
        .iter()
        .map(|(filter, id, direction)| LocalOverride {
            filter: (*filter).into(),
            id: (*id).into(),
            direction: *direction,
        })
        .collect()
}

/// The factor of the page with canonical id `page`, as the tweak computes it.
fn factor(ranking: &Ranking, page: &str) -> Score {
    chosen(ranking, page, None)
}

/// [`factor`] for a search with `choice`.
fn chosen(ranking: &Ranking, page: &str, choice: Option<&Choice>) -> Score {
    let host = crate::store::host(page);
    let domain = common::domain_id(host).unwrap_or_default();
    let labels = Arc::clone(&ranking.labels.read().unwrap());
    let factors = Factors {
        favor: ranking.favor,
        disfavor: ranking.disfavor,
        penalty: ranking.penalty,
        slop_shares: Arc::clone(&ranking.slop_shares.read().unwrap()),
        roles: roles(&labels, choice),
        termed: vec![None; labels.filters.len()],
        labels,
    };
    factors.factor(page, &domain, host)
}

#[test]
fn multipliers_and_penalty_come_from_the_environment() {
    let ranking = defaults();
    assert_eq!(
        (ranking.favor, ranking.disfavor, ranking.penalty),
        (1.5, 0.3, 0.5)
    );
    let vars = HashMap::from([
        ("MYRIAD_FAVOR_MULTIPLIER", "2"),
        ("MYRIAD_DISFAVOR_MULTIPLIER", " 0.1 "),
        ("MYRIAD_ADJACENCY_PENALTY", "1"),
    ]);
    let ranking = Ranking::from_env(|name| vars.get(name).map(|v| v.to_string())).unwrap();
    assert_eq!(
        (ranking.favor, ranking.disfavor, ranking.penalty),
        (2.0, 0.1, 1.0)
    );
    for (name, value) in [
        ("MYRIAD_FAVOR_MULTIPLIER", "0"),
        ("MYRIAD_FAVOR_MULTIPLIER", "much"),
        ("MYRIAD_DISFAVOR_MULTIPLIER", "-0.3"),
        ("MYRIAD_DISFAVOR_MULTIPLIER", "inf"),
        ("MYRIAD_ADJACENCY_PENALTY", "1.5"),
        ("MYRIAD_ADJACENCY_PENALTY", "NaN"),
    ] {
        let err = Ranking::from_env(|var| (var == name).then(|| value.to_string()))
            .err()
            .unwrap();
        assert!(err.contains(name), "{err}");
    }
}

#[test]
fn the_penalty_is_one_minus_p_to_the_slop_share() {
    let ranking = defaults();
    ranking.set_slop_shares(HashMap::from([
        ("mixed.test".to_owned(), 0.25),
        ("slop.test".to_owned(), 1.0),
    ]));
    assert_eq!(factor(&ranking, "clean.test/a"), 1.0);
    assert_eq!(factor(&ranking, "mixed.test/a"), 0.5_f32.powf(0.25));
    assert_eq!(factor(&ranking, "slop.test/a"), 0.5);
    let harsh = Ranking::new(1.5, 0.3, 0.9);
    harsh.set_slop_shares(HashMap::from([("mixed.test".to_owned(), 0.5)]));
    assert_eq!(
        factor(&harsh, "mixed.test:8080/a"),
        (1.0_f32 - 0.9).powf(0.5)
    );
}

/// Every poll hands over the filters; unchanged ones keep the page states read ahead.
#[tokio::test]
async fn an_unchanged_poll_keeps_the_labels_and_a_new_override_replaces_them() {
    let releases = || vec![(Some(Role::Favor), release("useful", 1, &["page:a.test/a"]))];
    let engine = spawn_engine(releases(), vec![]).await;
    let ranking = Ranking::from_env(|_| None).unwrap();
    let held = take(&ranking, &engine, &HashMap::new()).await.unwrap();
    let labels = || Arc::clone(&ranking.labels.read().unwrap());
    let before = labels();
    let held = take(&ranking, &engine, &held).await.unwrap();
    assert!(Arc::ptr_eq(&before, &labels()));
    let tagged = spawn_engine(
        releases(),
        vec![LocalOverride {
            filter: "useful".into(),
            id: "page:b.test/a".into(),
            direction: TagDirection::Belongs,
        }],
    )
    .await;
    take(&ranking, &tagged, &held).await.unwrap();
    assert!(!Arc::ptr_eq(&before, &labels()));
}

#[tokio::test]
async fn filters_from_the_engine_follow_the_precedence_rules() {
    let useful = release(
        "useful",
        3,
        &[
            "page:fav.test/1",
            "domain:favdomain.test",
            "page:both.test/1",
            "page:github.com/",
            "domain:github.com",
            "page:overridden.test/1",
        ],
    );
    let stance = release("stance", 1, &["page:dis.test/1", "page:both.test/1"]);
    let label_only = release("transphobic", 1, &["page:label.test/1"]);
    let engine = spawn_engine(
        vec![
            (Some(Role::Favor), useful),
            (Some(Role::Disfavor), stance),
            (None, label_only),
        ],
        overrides(&[
            (
                "useful",
                "page:overridden.test/1",
                TagDirection::DoesNotBelong,
            ),
            ("useful", "domain:local.test", TagDirection::Belongs),
            (
                "useful",
                "page:favdomain.test/2",
                TagDirection::DoesNotBelong,
            ),
            ("useful", "page:github.com/", TagDirection::Belongs),
            ("stance", "page:local.test/2", TagDirection::Belongs),
            ("transphobic", "page:plain.test/1", TagDirection::Belongs),
        ]),
    )
    .await;
    let ranking = defaults();
    ranking.set_slop_shares(HashMap::from([("fav.test".to_owned(), 1.0)]));
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    for (page, expected) in [
        ("plain.test/1", 1.0),
        // Favored by page and penalised by its host's slop share: the two cancel.
        ("fav.test/1", 1.0),
        ("favdomain.test/7", 1.5),
        ("dis.test/1", 0.3),
        // In a favor and a disfavor filter: both factors.
        ("both.test/1", 1.5 * 0.3),
        // A page override beats the filter and its domain's entry.
        ("overridden.test/1", 1.0),
        ("favdomain.test/2", 1.0),
        // Overrides add pages and domains the filters lack.
        ("local.test/1", 1.5),
        // ... and a favor override and a disfavor override multiply.
        ("local.test/2", 1.5 * 0.3),
        // The denylist: a platform root and domain are never labelled by a filter, its single
        // pages are; a local override still applies.
        ("github.com/someone", 1.0),
        ("github.com/", 1.5),
        // Label-tier uses other than favor and disfavor do not touch the score.
        ("label.test/1", 1.0),
    ] {
        assert_eq!(factor(&ranking, page), expected, "{page}");
    }
}

/// The largest label factor of a search with `choice` (`Factors::max_label`).
fn max_label(ranking: &Ranking, choice: Option<&Choice>) -> Score {
    let labels = Arc::clone(&ranking.labels.read().unwrap());
    Factors {
        favor: ranking.favor,
        disfavor: ranking.disfavor,
        penalty: ranking.penalty,
        slop_shares: Arc::default(),
        roles: roles(&labels, choice),
        termed: vec![None; labels.filters.len()],
        labels,
    }
    .max_label()
}

#[tokio::test]
async fn the_factors_of_every_filter_holding_a_page_multiply() {
    let engine = spawn_engine(
        vec![
            (
                Some(Role::Favor),
                release(
                    "useful",
                    1,
                    &["page:two.test/1", "page:one.test/1", "page:mixed.test/1"],
                ),
            ),
            (
                Some(Role::Favor),
                release("credible", 1, &["domain:two.test", "page:mixed.test/1"]),
            ),
            (
                Some(Role::Disfavor),
                release("stance", 1, &["page:mixed.test/1"]),
            ),
            (None, release("friendly", 1, &["page:one.test/1"])),
        ],
        vec![],
    )
    .await;
    let ranking = defaults();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    assert_eq!(factor(&ranking, "one.test/1"), 1.5);
    assert_eq!(factor(&ranking, "two.test/1"), 1.5 * 1.5);
    // Two favor filters and one disfavor filter, multiplied in the filters' order.
    let mixed = factor(&ranking, "mixed.test/1");
    assert!((mixed - 1.5 * 1.5 * 0.3).abs() < 1e-6, "{mixed}");
    // The bound of block skipping: each favor filter in use can raise a page.
    assert_eq!(max_label(&ranking, None), 1.5 * 1.5);
    let choice = Choice {
        favor: HashSet::from(["friendly".to_owned(), "useful".to_owned()]),
        disfavor: HashSet::from(["credible".to_owned()]),
    };
    assert_eq!(max_label(&ranking, Some(&choice)), 1.5 * 1.5);
    assert_eq!(chosen(&ranking, "one.test/1", Some(&choice)), 1.5 * 1.5);
    assert_eq!(chosen(&ranking, "two.test/1", Some(&choice)), 1.5 * 0.3);
    // A favor multiplier of 1 or less raises no page.
    let weak = Ranking::new(0.9, 0.3, 0.5);
    take(&weak, &engine, &HashMap::new()).await.unwrap();
    assert_eq!(max_label(&weak, None), 1.0);
}

#[tokio::test]
async fn a_choice_gives_label_filters_a_role_and_replaces_the_default_roles() {
    let engine = spawn_engine(
        vec![
            (
                Some(Role::Favor),
                release("useful", 1, &["page:fav.test/1"]),
            ),
            (
                None,
                release(
                    "friendly",
                    1,
                    &["page:label.test/1", "domain:labeldomain.test"],
                ),
            ),
        ],
        overrides(&[("friendly", "page:override.test/1", TagDirection::Belongs)]),
    )
    .await;
    let ranking = defaults();
    take(&ranking, &engine, &HashMap::new()).await.unwrap();
    let choice = |favor: &[&str], disfavor: &[&str]| Choice {
        favor: favor.iter().map(|name| name.to_string()).collect(),
        disfavor: disfavor.iter().map(|name| name.to_string()).collect(),
    };
    // Without a choice a label filter without a default role is neutral.
    for page in ["label.test/1", "labeldomain.test/2", "override.test/1"] {
        assert_eq!(factor(&ranking, page), 1.0, "{page}");
    }
    assert_eq!(factor(&ranking, "fav.test/1"), 1.5);
    let favor_label = choice(&["friendly"], &[]);
    for page in ["label.test/1", "labeldomain.test/2", "override.test/1"] {
        assert_eq!(chosen(&ranking, page, Some(&favor_label)), 1.5, "{page}");
    }
    // The filter favored by default does nothing unless named.
    assert_eq!(chosen(&ranking, "fav.test/1", Some(&favor_label)), 1.0);
    let swapped = choice(&["friendly"], &["useful"]);
    assert_eq!(chosen(&ranking, "fav.test/1", Some(&swapped)), 0.3);
    // Unknown names have no effect.
    let unknown = choice(&["nosuchfilter"], &[]);
    assert_eq!(chosen(&ranking, "fav.test/1", Some(&unknown)), 1.0);
    assert_eq!(ranking.unheld(&unknown), ["nosuchfilter"]);
    assert!(ranking.unheld(&swapped).is_empty());
}

#[tokio::test]
async fn files_are_fetched_again_only_for_a_new_manifest_and_kept_on_failure() {
    let first = spawn_engine(
        vec![(Some(Role::Favor), release("useful", 1, &["page:a.test/1"]))],
        vec![],
    )
    .await;
    let ranking = defaults();
    let held = take(&ranking, &first, &HashMap::new()).await.unwrap();
    assert_eq!(factor(&ranking, "a.test/1"), 1.5);
    // A newer version whose files the engine cannot serve: the old files stay in use.
    let newer = release("useful", 2, &["page:b.test/1"]);
    let set = FilterSet {
        releases: vec![SubscribedRelease {
            default_role: Some(Role::Favor),
            manifest: newer.manifest().clone(),
            local_name: None,
            holder_key: None,
            in_index: false,
        }],
        overrides: vec![],
        events: vec![],
    };
    let broken = Router::new().route(
        "/filters",
        get(move || {
            let set = set.clone();
            async move { Json(set) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, broken).await.unwrap() });
    let held = take(&ranking, &format!("http://{addr}"), &held)
        .await
        .unwrap();
    assert_eq!(factor(&ranking, "a.test/1"), 1.5);
    let second = spawn_engine(vec![(Some(Role::Disfavor), newer)], vec![]).await;
    let held = take(&ranking, &second, &held).await.unwrap();
    assert_eq!(factor(&ranking, "a.test/1"), 1.0);
    assert_eq!(factor(&ranking, "b.test/1"), 0.3);
    // A filter the engine no longer serves is kept over one answer, then dropped.
    let empty = spawn_engine(vec![], vec![]).await;
    let held = take(&ranking, &empty, &held).await.unwrap();
    assert_eq!(factor(&ranking, "b.test/1"), 0.3);
    let held = take(&ranking, &empty, &held).await.unwrap();
    assert_eq!(factor(&ranking, "b.test/1"), 1.0);
    assert!(take(&ranking, "http://127.0.0.1:9", &held).await.is_err());
}
