//! `GET /health` and `GET /stats`.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use common::{Health, IndexStats};

use crate::blocking::ended;
use crate::routes::Side;
use crate::store::Store;

/// 503 once either index can no longer write (a panic while writing poisoned its writer, ADR
/// 0012 Q6), so the failure shows where operators and the Makefile look; else 200. The body is
/// the same.
pub(crate) async fn health(stores: [Arc<Store>; 2]) -> (StatusCode, Json<Health>) {
    let status = if stores.iter().all(|store| store.writable()) {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let health = Health {
        service: env!("CARGO_PKG_NAME").to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        crawler: None,
    };
    (status, Json(health))
}

/// `GET /stats`: the public index's committed pages and the filters it holds as terms (D0045);
/// the private index is never counted.
pub(crate) async fn stats(State(side): State<Side>) -> Json<IndexStats> {
    let store = Arc::clone(&side.store);
    // Counting a filter's pages reads its postings.
    let filters = tokio::task::spawn_blocking(move || store.filter_terms()).await;
    let filters = match filters {
        Ok(Ok(filters)) => filters,
        Ok(Err(err)) => {
            tracing::warn!("filter terms for /stats: {err}");
            Vec::new()
        }
        Err(err) => {
            tracing::warn!("filter terms for /stats: task {}", ended(&err));
            Vec::new()
        }
    };
    Json(IndexStats {
        pages: side.store.pages(),
        free_bytes: side.store.free_bytes(),
        filters,
    })
}

#[cfg(test)]
mod tests {
    use reqwest::StatusCode;

    use common::{Health, IndexStats};

    use crate::testutil::{page, spawn, spawn_stores};

    #[tokio::test]
    async fn health_reports_service_name_and_version() {
        let node = spawn().await;
        let health: Health = reqwest::get(format!("{}/health", node.base))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health.service, "index");
        assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn health_answers_503_once_a_panic_poisoned_a_writer() {
        let (node, public, private, _) = spawn_stores(1).await;
        let health = || async {
            let response = reqwest::get(format!("{}/health", node.base)).await.unwrap();
            let status = response.status();
            let body: Health = response.json().await.unwrap();
            assert_eq!(body.service, "index");
            status
        };
        assert_eq!(health().await, StatusCode::OK);
        private.poison_writer();
        assert_eq!(health().await, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            node.ingest("/private/documents", &page("https://a.test/1", "word"))
                .await,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        // The other index still writes, and both still search.
        assert_eq!(
            node.ingest("/documents", &page("https://a.test/1", "word"))
                .await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(node.search("/search", "word").await.results.len(), 1);
        assert!(public.writable());
    }

    #[tokio::test]
    async fn stats_count_the_committed_public_pages_only() {
        let (node, public, _private, _) = spawn_stores(100).await;
        let stats = async || -> IndexStats {
            let response = reqwest::get(format!("{}/stats", node.base)).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            response.json().await.unwrap()
        };
        assert_eq!(stats().await.pages, 0);
        for url in ["https://a.test/1", "https://b.test/2", "https://c.test/3"] {
            node.ingest("/documents", &page(url, "word")).await;
            node.ingest("/private/documents", &page(url, "word")).await;
        }
        assert_eq!(stats().await.pages, 0, "waiting for their commit");
        public.commit_pending().unwrap();
        assert_eq!(stats().await.pages, 3);
        node.http
            .post(format!("{}/delete", node.base))
            .json(&serde_json::json!({ "pages": ["a.test/1"] }))
            .send()
            .await
            .unwrap();
        assert_eq!(stats().await.pages, 2);
        let private = reqwest::get(format!("{}/private/stats", node.base))
            .await
            .unwrap();
        assert_eq!(private.status(), StatusCode::NOT_FOUND);
        let json: serde_json::Value = reqwest::get(format!("{}/stats", node.base))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(json["pages"], 2);
        assert!(json.as_object().unwrap().keys().all(|key| key != "private"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stats_carry_the_free_bytes_of_the_data_directory() {
        let node = spawn().await;
        let stats: IndexStats = reqwest::get(format!("{}/stats", node.base))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(stats.free_bytes.is_some_and(|free| free > 0));
    }
}
