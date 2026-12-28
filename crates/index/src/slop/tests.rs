use reqwest::StatusCode;
use tempfile::TempDir;

use super::*;
use crate::testutil::{Node, page, spawn, spawn_in, spawn_stores};

fn count(blocked: u32, ingested: u32) -> SlopCount {
    SlopCount { blocked, ingested }
}

#[test]
fn the_share_is_blocked_over_blocked_and_ingested_pages() {
    assert_eq!(share(&count(1, 3)), 0.25);
    assert_eq!(share(&count(2, 0)), 1.0);
    assert_eq!(share(&count(0, 5)), 0.0);
    assert_eq!(share(&count(0, 0)), 0.0);
    let held = shares(&BTreeMap::from([
        ("mixed.test".to_owned(), count(1, 1)),
        ("clean.test".to_owned(), count(0, 7)),
    ]));
    assert_eq!(held, HashMap::from([("mixed.test".to_owned(), 0.5)]));
}

#[test]
fn beyond_the_host_cap_left_out_hosts_and_then_the_lowest_shares_are_dropped() {
    let dir = TempDir::new().unwrap();
    let ranking = Arc::new(Ranking::from_env(|_| None).unwrap());
    let slop = SlopCounts::load(dir.path(), ranking).unwrap();
    let mut named: BTreeMap<String, SlopCount> = (0..SLOP_HOSTS)
        .map(|n| (format!("old{n}.test"), count(1, 1)))
        .collect();
    named.insert("old0.test".into(), count(9, 1));
    slop.update(&named).unwrap();
    assert_eq!(slop.counts().len(), SLOP_HOSTS);
    // One host over: a left-out host at the lowest share goes, the named ones stay.
    slop.update(&BTreeMap::from([
        ("new.test".to_owned(), count(0, 1)),
        ("old1.test".to_owned(), count(1, 4)),
    ]))
    .unwrap();
    let counts = slop.counts();
    assert_eq!(counts.len(), SLOP_HOSTS);
    assert_eq!(
        (counts["new.test"], counts["old1.test"], counts["old0.test"]),
        (count(0, 1), count(1, 4), count(9, 1))
    );
    // More named hosts than the cap: every left-out host goes, then the lowest share.
    let mut named: BTreeMap<String, SlopCount> = (0..=SLOP_HOSTS)
        .map(|n| (format!("next{n}.test"), count(1, 0)))
        .collect();
    named.insert("next0.test".into(), count(1, 99));
    slop.update(&named).unwrap();
    let counts = slop.counts();
    assert_eq!(counts.len(), SLOP_HOSTS);
    assert!(counts.keys().all(|host| host.starts_with("next")));
    assert!(!counts.contains_key("next0.test"));
}

#[test]
fn an_invalid_file_fails_the_load_naming_it() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("slop-counts.json"), "{\"a.test\": 0.5}").unwrap();
    let ranking = Arc::new(Ranking::from_env(|_| None).unwrap());
    let err = SlopCounts::load(dir.path(), ranking).err().unwrap();
    assert!(err.contains("slop-counts.json"), "{err}");
}

impl Node {
    async fn put_slop_counts(&self, body: serde_json::Value) -> StatusCode {
        self.http
            .put(format!("{}/slop-counts", self.base))
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn slop_counts(&self) -> serde_json::Value {
        let response = self
            .http
            .get(format!("{}/slop-counts", self.base))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    async fn first(&self, path: &str) -> String {
        self.search(path, "word").await.results[0].url.clone()
    }
}

/// `{"blocked": b, "ingested": i}`.
fn counts_json(blocked: u32, ingested: u32) -> serde_json::Value {
    serde_json::json!({ "blocked": blocked, "ingested": ingested })
}

#[tokio::test]
async fn slop_counts_lower_a_hosts_public_results_by_the_penalty() {
    let node = spawn().await;
    // The slop host's page has the better BM25, by less than the penalty's factor 2.
    for (url, text) in [
        ("https://slop.test/a", "word word"),
        ("https://clean.test/a", "word"),
    ] {
        node.ingest("/documents", &page(url, text)).await;
        node.ingest("/private/documents", &page(url, text)).await;
    }
    let put = async |body| assert_eq!(node.put_slop_counts(body).await, StatusCode::NO_CONTENT);
    put(serde_json::json!({ "clean.test": counts_json(1, 0) })).await;
    assert_eq!(node.first("/search").await, "https://slop.test/a");
    // Both counts 0 remove the host; hosts are matched in lowercase.
    put(serde_json::json!({ "clean.test": counts_json(0, 0), "SLOP.test": counts_json(3, 0) }))
        .await;
    assert_eq!(node.first("/search").await, "https://clean.test/a");
    assert_eq!(
        node.slop_counts().await,
        serde_json::json!({ "slop.test": counts_json(3, 0) })
    );
    // The private index has no penalty.
    assert_eq!(node.first("/private/search").await, "https://slop.test/a");
    // No blocked page: the host's counts stay, its penalty goes.
    put(serde_json::json!({ "slop.test": counts_json(0, 3) })).await;
    assert_eq!(node.first("/search").await, "https://slop.test/a");
    assert_eq!(
        node.slop_counts().await,
        serde_json::json!({ "slop.test": counts_json(0, 3) })
    );
    for bad in [
        serde_json::json!({ "slop.test": 0.5 }),
        serde_json::json!({ "slop.test": { "blocked": 1 } }),
        serde_json::json!({ "slop.test": { "blocked": -1, "ingested": 0 } }),
        serde_json::json!(["slop.test"]),
    ] {
        let status = node.put_slop_counts(bad.clone()).await;
        assert!(status.is_client_error(), "{bad}: {status}");
    }
}

#[tokio::test]
async fn a_put_replaces_the_named_hosts_and_keeps_the_others() {
    let node = spawn().await;
    for (url, text) in [
        ("https://slop.test/a", "word word"),
        ("https://clean.test/a", "word"),
        ("https://mixed.test/a", "word"),
    ] {
        node.ingest("/documents", &page(url, text)).await;
    }
    let put = async |body| assert_eq!(node.put_slop_counts(body).await, StatusCode::NO_CONTENT);
    put(serde_json::json!({ "slop.test": counts_json(2, 0), "mixed.test": counts_json(1, 1) }))
        .await;
    assert_ne!(node.first("/search").await, "https://slop.test/a");
    // A crawler names only the hosts it touched since its last send.
    put(serde_json::json!({ "mixed.test": counts_json(1, 3), "clean.test": counts_json(0, 5) }))
        .await;
    put(serde_json::json!({})).await;
    assert_ne!(node.first("/search").await, "https://slop.test/a");
    assert_eq!(
        node.slop_counts().await,
        serde_json::json!({
            "clean.test": counts_json(0, 5),
            "mixed.test": counts_json(1, 3),
            "slop.test": counts_json(2, 0),
        })
    );
    put(serde_json::json!({ "slop.test": counts_json(0, 0) })).await;
    assert_eq!(node.first("/search").await, "https://slop.test/a");
    assert!(node.slop_counts().await.get("slop.test").is_none());
}

#[tokio::test]
async fn an_index_restart_keeps_the_counts_and_the_penalty() {
    let (node, public, private, _) = spawn_stores(1).await;
    for (url, text) in [
        ("https://slop.test/a", "word word"),
        ("https://clean.test/a", "word"),
    ] {
        node.ingest("/documents", &page(url, text)).await;
    }
    let body =
        serde_json::json!({ "slop.test": counts_json(4, 0), "clean.test": counts_json(0, 9) });
    assert_eq!(
        node.put_slop_counts(body.clone()).await,
        StatusCode::NO_CONTENT
    );
    drop((public, private));
    let (node, ..) = spawn_in(node.stop().await, 1).await;
    assert_eq!(node.slop_counts().await, body);
    assert_eq!(node.first("/search").await, "https://clean.test/a");
}

#[tokio::test]
async fn a_batch_of_5000_hosts_with_the_longest_names_is_taken() {
    let node = spawn().await;
    let label = "a".repeat(63);
    let batch: serde_json::Map<String, serde_json::Value> = (0..5_000)
        .map(|n| {
            let host = format!("{n:05}{label}.{label}.{label}.{}", &label[..56]);
            assert_eq!(host.len(), 253);
            (host, counts_json(u32::MAX, u32::MAX))
        })
        .collect();
    let body = serde_json::to_vec(&batch).unwrap();
    assert!(body.len() > 1_400_000, "{}", body.len());
    let response = node
        .http
        .put(format!("{}/slop-counts", node.base))
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(node.slop_counts().await.as_object().unwrap().len(), 5_000);
}
