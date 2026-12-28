use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use common::{CrawlStatus, Health};

use crate::crawl::Crawler;

/// 503 while the crawler looks stuck (D0010), else 200; the body is the same.
pub(crate) async fn health(State(crawler): State<Arc<Crawler>>) -> (StatusCode, Json<Health>) {
    let (activity, stuck) = crawler.activity();
    let status = if stuck {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    let health = Health {
        service: env!("CARGO_PKG_NAME").to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        crawler: Some(activity),
    };
    (status, Json(health))
}

pub(crate) async fn status(State(crawler): State<Arc<Crawler>>) -> Json<CrawlStatus> {
    Json(crawler.status())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::Scope;
    use crate::testutil::{crawler, spawn};

    #[tokio::test]
    async fn health_reports_service_name_and_version() {
        let base = spawn(crawler()).await;
        let health: Health = reqwest::get(format!("{base}/health"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health.service, "crawler");
        assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn status_reports_a_scope_without_seeds_as_finished() {
        let crawler = crawler();
        let base = spawn(Arc::clone(&crawler)).await;
        let get = || async {
            reqwest::get(format!("{base}/status"))
                .await
                .unwrap()
                .json::<CrawlStatus>()
                .await
                .unwrap()
        };
        assert_eq!(get().await, CrawlStatus::default());
        Arc::clone(&crawler).crawl(Vec::new(), Scope::Private).await;
        let status = get().await;
        assert!(status.private.finished);
        assert!(!status.public.finished);
        assert!(status.private.hosts.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn status_carries_the_free_bytes_of_the_data_directory() {
        let config = crate::crawl::Config {
            data_dir: Some(std::env::temp_dir()),
            ..Default::default()
        };
        let base = spawn(Arc::new(Crawler::new("http://127.0.0.1:9", config))).await;
        let status: CrawlStatus = reqwest::get(format!("{base}/status"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(status.disk_free_bytes.is_some_and(|free| free > 0));
    }
}
