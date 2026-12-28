use reqwest::StatusCode;
use serde_json::Value;

use common::TagDirection::Belongs;

use crate::testutil::{Service, Tagger, meta_file, node, root, root_var, taggers, votes};

#[tokio::test]
async fn the_store_is_seeded_once_and_then_keeps_its_filters() {
    let service = Service::start(&[("MYRIAD_FILTERS_META", &meta_file())]).await;
    let register: Value = common::store::read_json(&service.dir.path().join("filters.json"))
        .unwrap()
        .unwrap();
    assert_eq!(register.as_array().unwrap().len(), 4);
    assert_eq!(register[2]["title"], "Transphobic");
    // A changed MYRIAD_FILTERS, and no metadata file: only a new block filter joins.
    let restarted = service
        .restart(&[("MYRIAD_FILTERS", "slop block,extra label,more block")])
        .await;
    let names: Vec<String> = restarted
        .filter_index()
        .await
        .filters
        .into_iter()
        .map(|filter| filter.name)
        .collect();
    assert_eq!(
        names,
        ["slop", "useful", "transphobic", "trans-friendly", "more"]
    );
    let index = restarted.filter_index().await;
    assert_eq!(index.filters[2].title.as_deref(), Some("Transphobic"));
    let tag = Tagger::new(&node(1), restarted.today() - 8).tag(
        "page:extra.test/1",
        "extra",
        Belongs,
        restarted.today(),
    );
    assert_eq!(restarted.send(&tag).await, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn chain_votes_become_reports_when_the_root_is_no_longer_configured() {
    let service = Service::start(&[("MYRIAD_ROOT", &root_var())]).await;
    let today = service.today();
    let community = [Tagger::chained(&node(6), &root(), today - 8, today - 20)];
    service
        .send_all(votes(
            &service,
            &community,
            "page:unrooted.test/1",
            "slop",
            Belongs,
        ))
        .await;
    service.filters.persist().unwrap();
    let unrooted = service.restart(&[]).await;
    assert_eq!(unrooted.held("slop", "page:unrooted.test/1"), (0, 1));
}

/// The bytes of each document of `filter`: an unchanged document is not written again.
fn documents(service: &Service, filter: &str) -> std::collections::BTreeMap<String, Vec<u8>> {
    let dir = crate::store::filter_dir(service.dir.path(), filter);
    common::store::names(&dir)
        .unwrap()
        .into_iter()
        .map(|name| {
            let bytes = common::store::read(&dir.join(&name)).unwrap().unwrap();
            (name, bytes)
        })
        .collect()
}

#[tokio::test]
async fn a_vote_rewrites_only_the_files_it_changes() {
    let service = Service::start(&[]).await;
    let status = service
        .maintain(
            reqwest::Method::PUT,
            "/filters/useful/reference",
            serde_json::json!({ "ids": ["page:ref.test/1"] }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let before = documents(&service, "useful");
    assert!(before.contains_key("reference.json"));

    let taggers = [Tagger::new(&node(1), service.today() - 8)];
    service
        .send_all(votes(
            &service,
            &taggers,
            "page:v.test/1",
            "useful",
            Belongs,
        ))
        .await;
    service.filters.persist().unwrap();
    let after = documents(&service, "useful");

    let changed: Vec<&str> = after
        .iter()
        .filter(|(name, bytes)| before.get(*name) != Some(*bytes))
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(changed, ["authors.json", "votes.json"]);
    // Nothing changed, nothing written.
    service.filters.persist().unwrap();
    assert_eq!(documents(&service, "useful"), after);
}

#[tokio::test]
async fn a_failed_write_is_retried_and_skipped_files_do_not_hide_the_lost_one() {
    use std::os::unix::fs::PermissionsExt;
    let service = Service::start(&[]).await;
    let taggers = [Tagger::new(&node(1), service.today() - 8)];
    let send = |id: &str| votes(&service, &taggers, id, "useful", Belongs);
    service.send_all(send("page:w.test/1")).await;
    service.filters.persist().unwrap();
    service.send_all(send("page:w.test/2")).await;
    let dir = crate::store::filter_dir(service.dir.path(), "useful");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
    let failed = service.filters.persist();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    // A process running as root ignores the directory mode and cannot fail this way.
    if failed.is_ok() {
        return;
    }
    service.filters.persist().unwrap();
    let restarted = service.restart(&[]).await;
    assert_eq!(restarted.held("useful", "page:w.test/1"), (1, 0));
    assert_eq!(restarted.held("useful", "page:w.test/2"), (1, 0));
}

#[tokio::test]
async fn a_restart_reads_back_the_state_that_was_written() {
    let service = Service::start(&[]).await;
    let taggers = taggers(&service, &node(1), 3);
    service
        .send_all(votes(&service, &taggers, "page:r.test/1", "slop", Belongs))
        .await;
    service
        .send_all(votes(
            &service,
            &taggers[..1],
            "page:r.test/2",
            "useful",
            Belongs,
        ))
        .await;
    service.filters.persist().unwrap();
    let written = service.documents();

    let restarted = service.restart(&[]).await;
    for filter in restarted.filters.state.lock().unwrap().iter_mut() {
        filter.dirty = true;
    }
    restarted.filters.persist().unwrap();
    // Every file written before is byte for byte the same (filters never written gain empty files).
    let again: std::collections::HashMap<_, _> = restarted.documents().into_iter().collect();
    for (path, bytes) in written {
        assert!(
            again.get(&path) == Some(&bytes),
            "{} differs",
            path.display()
        );
    }
    assert_eq!(restarted.held("useful", "page:r.test/2"), (1, 0));
}
