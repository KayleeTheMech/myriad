use reqwest::StatusCode;

use common::{IngestDocument, PageRecord};

use super::*;
use crate::testutil::{Node, page, spawn, spawn_stores};

impl Node {
    async fn pages(&self, query: &str) -> Vec<PageRecord> {
        let response = self
            .http
            .get(format!("{}/pages?{query}", self.base))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{query}");
        response.json().await.unwrap()
    }
}

#[tokio::test]
async fn the_page_list_answers_the_public_index_oldest_first_with_validators() {
    let node = spawn().await;
    for (url, at, etag) in [
        ("https://b.test/", 20, Some("\"b\"")),
        ("https://a.test/", 20, None),
        ("https://c.test/", 10, None),
        ("https://d.test/", 30, None),
    ] {
        let document = IngestDocument {
            crawled_at: at,
            etag: etag.map(str::to_owned),
            last_modified: Some("Wed, 21 Oct 2026 07:28:00 GMT".into()),
            ..page(url, "word")
        };
        assert_eq!(
            node.ingest("/documents", &document).await,
            StatusCode::NO_CONTENT
        );
        node.ingest("/private/documents", &page("https://private.test/", "word"))
            .await;
    }
    let records = node.pages("crawled_before=30&limit=2").await;
    assert_eq!(
        records,
        [
            PageRecord {
                id: "c.test/".into(),
                url: "https://c.test/".into(),
                crawled_at: 10,
                etag: None,
                last_modified: Some("Wed, 21 Oct 2026 07:28:00 GMT".into()),
            },
            PageRecord {
                id: "a.test/".into(),
                url: "https://a.test/".into(),
                crawled_at: 20,
                etag: None,
                last_modified: Some("Wed, 21 Oct 2026 07:28:00 GMT".into()),
            },
        ]
    );
    // Past the last record of an answer.
    let next = node
        .pages("crawled_before=30&after_crawled_at=20&after_id=a.test/")
        .await;
    assert_eq!(next.len(), 1);
    assert_eq!(
        (next[0].id.as_str(), next[0].etag.as_deref()),
        ("b.test/", Some("\"b\""))
    );
    // Without a bound, every page; never the private index's.
    let ids: Vec<String> = node.pages("").await.into_iter().map(|r| r.id).collect();
    assert_eq!(ids, ["c.test/", "a.test/", "b.test/", "d.test/"]);
    for path in [
        "/pages?after_id=a.test/",
        "/pages?limit=many",
        "/private/pages",
    ] {
        let status = node
            .http
            .get(format!("{}{path}", node.base))
            .send()
            .await
            .unwrap()
            .status();
        assert!(status.is_client_error(), "{path}: {status}");
    }
}

#[tokio::test]
async fn the_page_list_is_capped_at_1000_records() {
    let (node, public, _, _) = spawn_stores(2_000).await;
    for n in 0..1_001 {
        let url = format!("https://cap.test/{n}");
        let id = common::canonical_page_id(&url).unwrap();
        public.ingest(&id, &page(&url, "word")).unwrap();
    }
    public.commit_pending().unwrap();
    assert_eq!(node.pages("limit=5000").await.len(), 1_000);
    assert_eq!(node.pages("").await.len(), 1_000);
    assert_eq!(node.pages("limit=3").await.len(), 3);
}

#[tokio::test]
async fn known_pages_are_the_committed_public_ones_asked_for() {
    let (node, public, _, _) = spawn_stores(100).await;
    for url in ["https://a.test/1", "https://b.test/2", "https://c.test/3"] {
        node.ingest("/documents", &page(url, "word")).await;
        node.ingest("/private/documents", &page("https://private.test/", "word"))
            .await;
    }
    public.commit_pending().unwrap();
    node.ingest("/documents", &page("https://pending.test/", "word"))
        .await;
    node.http
        .post(format!("{}/delete", node.base))
        .json(&serde_json::json!({ "pages": ["b.test/2"] }))
        .send()
        .await
        .unwrap();
    public.commit_pending().unwrap();
    node.ingest("/documents", &page("https://late.test/", "word"))
        .await;
    let known = async |ids: serde_json::Value| {
        node.http
            .post(format!("{}/pages/known", node.base))
            .json(&ids)
            .send()
            .await
            .unwrap()
    };
    let answer = known(serde_json::json!([
        "c.test/3",
        "a.test/1",
        "b.test/2",
        "made-up.test/",
        "private.test/",
        "pending.test/",
        "late.test/"
    ]))
    .await;
    assert_eq!(answer.status(), StatusCode::OK);
    let ids: Vec<String> = answer.json().await.unwrap();
    // `pending.test` was committed by the delete; `late.test` waits for its commit.
    assert_eq!(ids, ["c.test/3", "a.test/1", "pending.test/"]);
    let too_many: Vec<String> = (0..=MAX_KNOWN_IDS).map(|n| format!("x.test/{n}")).collect();
    let answer = known(serde_json::json!(too_many)).await;
    assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
    let private = node
        .http
        .post(format!("{}/private/pages/known", node.base))
        .json(&serde_json::json!(["private.test/"]))
        .send()
        .await
        .unwrap();
    assert_eq!(private.status(), StatusCode::NOT_FOUND);
}
