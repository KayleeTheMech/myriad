use std::time::{Duration, Instant};

use reqwest::StatusCode;

use common::TagDirection::Belongs;
use common::subscription;
use common::{Tag, Tier};

use super::*;
use crate::state::unix_now;
use crate::testutil::{Service, node, taggers, votes};

#[tokio::test]
async fn automatic_signing_produces_a_release_that_a_subscriber_accepts() {
    let service = Service::start(&[("MYRIAD_RELEASE_INTERVAL_SECS", "1")]).await;
    let _tasks = spawn_tasks(&service.filters);
    let id = "page:auto.test/1";
    service
        .send_all(votes(
            &service,
            &taggers(&service, &node(1), 3),
            id,
            "slop",
            Belongs,
        ))
        .await;
    let started = Instant::now();
    let (slop, useful) = (
        service.subscription("slop", Tier::Block),
        service.subscription("useful", Tier::Label),
    );
    let cap = service.filters.config.label_cap;
    let first = loop {
        assert!(started.elapsed() < Duration::from_secs(10), "no release");
        match subscription::fetch(&service.http, &slop, None, unix_now(), cap).await {
            Ok(Some(release)) if release.bloom.contains(id) => break release,
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    };
    let useful = loop {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no useful release"
        );
        match subscription::fetch(&service.http, &useful, None, unix_now(), cap).await {
            Ok(Some(release)) => break release,
            _ => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    };
    assert_eq!(useful.bloom.manifest().tier, common::Tier::Label);
    assert!(first.bloom.manifest().expires_at >= unix_now() + 7 * 86_400 - 60);
    let next = loop {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no second release"
        );
        match subscription::fetch(&service.http, &slop, Some(first.version()), unix_now(), cap)
            .await
        {
            Ok(Some(release)) => break release,
            Ok(None) => tokio::time::sleep(Duration::from_millis(100)).await,
            Err(err) => panic!("{err}"),
        }
    };
    assert!(next.version() > first.version());
    assert_ne!(next.bloom.manifest().seed, first.bloom.manifest().seed);
    assert!(next.bloom.contains(id));
}

/// Gate: at least 1,000 tags/s in a release build (`cargo test --release -p filters throughput`),
/// with the compose volume of 100,000 tags and the store written every second meanwhile. A
/// debug build sends 1,000 and only reports its rate.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn throughput_is_at_least_1000_tags_per_second_in_release_builds() {
    let service = Service::start(&[("MYRIAD_TAG_DOMAIN_CAP", "1000000")]).await;
    let _tasks = spawn_tasks(&service.filters);
    let group = taggers(&service, &node(1), 5);
    let day = service.today();
    let count = if cfg!(debug_assertions) {
        1_000
    } else {
        100_000
    };
    let tags: Vec<Tag> = (0..count)
        .map(|i| group[i % 5].tag(&format!("page:speed.test/{}", i / 5), "slop", Belongs, day))
        .collect();
    let started = Instant::now();
    let mut sending = tokio::task::JoinSet::new();
    for chunk in tags.chunks(count / 32) {
        let requests: Vec<_> = chunk
            .iter()
            .map(|tag| {
                let body = serde_json::to_vec(tag).unwrap();
                let issuer = tag.certificate.as_ref().map(|c| c.issuer_key.as_str());
                service.forwarded(&body, &crate::testutil::forwarder(issuer))
            })
            .collect();
        sending.spawn(async move {
            for request in requests {
                let status = request.send().await.unwrap().status();
                assert_eq!(status, StatusCode::ACCEPTED);
            }
        });
    }
    while let Some(done) = sending.join_next().await {
        done.unwrap();
    }
    service.filters.persist().unwrap();
    let rate = count as f64 / started.elapsed().as_secs_f64();
    eprintln!("{count} tags at {rate:.0} tags/s");
    if !cfg!(debug_assertions) {
        assert!(rate >= 1_000.0, "{rate:.0} tags/s");
    }
    service.release().await;
    let entries = service.entries("slop").await;
    assert_eq!(entries.len(), count / 5 + 1);
    assert_eq!(entries["domain:speed.test"], "cull", "every page is slop");
}
