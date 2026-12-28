use reqwest::StatusCode;

use common::{Tier, signing};

use crate::testutil::{Service, meta_file, node, public};

#[tokio::test]
async fn health_answers_and_releases_are_404_before_the_first() {
    let service = Service::start(&[]).await;
    let health: common::Health = reqwest::get(format!("{}/health", service.public))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health.service, "filters");
    assert_eq!(health.crawler, None);
    assert_eq!(
        reqwest::get(format!("{}/health", service.maintainer))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    for part in ["manifest", "bloom"] {
        let status = reqwest::get(format!("{}/filters/slop/{part}", service.public))
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn health_answers_503_once_a_panic_poisoned_the_filters_state() {
    let service = Service::start(&[]).await;
    std::thread::scope(|scope| {
        let _ = scope
            .spawn(|| {
                let _state = service.filters.state.lock().unwrap();
                panic!("panic while holding the filters' state, on purpose");
            })
            .join();
    });
    for base in [&service.public, &service.maintainer] {
        let status = reqwest::get(format!("{base}/health"))
            .await
            .unwrap()
            .status();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }
}

#[tokio::test]
async fn the_filter_index_is_signed_by_the_filters_key_and_carries_the_metadata() {
    let service = Service::start(&[("MYRIAD_FILTERS_META", &meta_file())]).await;
    let index = service.filter_index().await;
    assert!(signing::verify_filter_index(
        &index,
        &service.filters.public_key
    ));
    assert!(!signing::verify_filter_index(&index, &public(&node(1))));
    assert_eq!(index.day, service.today());
    let summary: Vec<(&str, Tier, Option<&str>, Option<&str>)> = index
        .filters
        .iter()
        .map(|filter| {
            (
                filter.name.as_str(),
                filter.tier,
                filter.tone.as_deref(),
                filter.title.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("slop", Tier::Block, Some("grey"), Some("Slop")),
            ("useful", Tier::Label, Some("grey"), Some("Useful")),
            ("transphobic", Tier::Label, Some("red"), Some("Transphobic")),
            (
                "trans-friendly",
                Tier::Label,
                Some("green"),
                Some("Trans-friendly")
            ),
        ]
    );
    assert!(
        index
            .filters
            .iter()
            .all(|filter| filter.description.is_some() && filter.criteria.is_some())
    );
    // The same signed index all day, a new one the next.
    assert_eq!(service.filter_index().await, index);
    service.advance_days(1);
    let next = service.filter_index().await;
    assert_eq!(next.day, index.day + 1);
    assert!(signing::verify_filter_index(
        &next,
        &service.filters.public_key
    ));

    // Without the file: names and uses only.
    let plain = Service::start(&[("MYRIAD_FILTERS", "slop block,notes label")]).await;
    let index = plain.filter_index().await;
    assert!(signing::verify_filter_index(
        &index,
        &plain.filters.public_key
    ));
    let expected: Vec<common::FilterInfo> = [("slop", Tier::Block), ("notes", Tier::Label)]
        .into_iter()
        .map(|(name, tier)| common::FilterInfo {
            name: name.into(),
            tier,
            tone: None,
            title: None,
            description: None,
            criteria: None,
        })
        .collect();
    assert_eq!(index.filters, expected);
}
