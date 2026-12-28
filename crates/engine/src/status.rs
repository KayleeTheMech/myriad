//! The node's health, search defaults and stats for the web's pages.

use std::sync::Arc;
use std::time::Duration;

use axum::{Json, extract::State};

use common::{Health, IndexStats, NodeStats, SearchDefaults, Trust};

use crate::peers;
use crate::state::Engine;

/// Bounds the index's `GET /stats`: the web shows the stats on every page, which a hung index
/// must not hold.
const STATS_TIMEOUT: Duration = Duration::from_secs(1);

pub async fn health() -> Json<Health> {
    Json(Health {
        service: env!("CARGO_PKG_NAME").to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        crawler: None,
    })
}

/// The switches' node defaults, so the web renders its boxes without a copy of the setting.
pub async fn defaults(State(engine): State<Arc<Engine>>) -> Json<SearchDefaults> {
    Json(SearchDefaults {
        local_only: engine.config.local_only,
        low_trust: engine.config.low_trust,
    })
}

/// `GET /stats` (D0085). `community_nodes` needs community nodes (D0073) and `eligible_voters` each
/// community node's count of its taggers past probation, so both are left out for now.
pub async fn stats(State(engine): State<Arc<Engine>>) -> Json<NodeStats> {
    let peers = |trust: Trust| {
        let configured = 0..engine.config.peers.len();
        configured
            .filter(|&i| peers::trust(&engine, i) == trust)
            .count() as u64
    };
    let index = index_stats(&engine).await;
    Json(NodeStats {
        pages: index.as_ref().map(|stats| stats.pages),
        index_free_bytes: index.and_then(|stats| stats.free_bytes),
        high_trust_peers: Some(peers(Trust::High)),
        low_trust_peers: Some(peers(Trust::Low)),
        filters: Some(engine.filters.read().unwrap().len() as u64),
        ..NodeStats::default()
    })
}

/// The public index's committed pages, or `None` when the index does not answer in time.
pub async fn index_pages(engine: &Engine) -> Option<u64> {
    index_stats(engine).await.map(|stats| stats.pages)
}

/// The index's `/stats`, or `None` when it does not answer in time.
async fn index_stats(engine: &Engine) -> Option<IndexStats> {
    let url = engine.config.index_url.join("stats").ok()?;
    match engine.http.get(url).timeout(STATS_TIMEOUT).send().await {
        // The termed filters (D0045) take about 200 bytes each.
        Ok(response) => peers::read_json::<IndexStats>(response, 64 * 1024).await,
        Err(err) => {
            tracing::warn!("index stats request failed: {}", err.without_url());
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use axum::{Router, routing::get};
    use tokio::net::TcpListener;

    use common::signing;

    use super::*;
    use crate::testutil::*;

    #[tokio::test]
    async fn health_reports_service_name_and_version() {
        let node = Node::start(&[("MYRIAD_INDEX_URL", "http://127.0.0.1:1")]).await;
        let health: Health = reqwest::get(format!("{}/health", node.user))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(health.service, "engine");
        assert_eq!(health.version, env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn defaults_report_the_configured_switch_defaults() {
        let index = ("MYRIAD_INDEX_URL", "http://127.0.0.1:1");
        for (vars, expected) in [
            (vec![index], r#"{"local_only":false,"low_trust":false}"#),
            (
                vec![index, ("MYRIAD_LOCAL_ONLY", "true")],
                r#"{"local_only":true,"low_trust":false}"#,
            ),
            (
                vec![index, ("MYRIAD_QUERY_LOW_TRUST", " true ")],
                r#"{"local_only":false,"low_trust":true}"#,
            ),
        ] {
            let node = Node::start(&vars).await;
            let response = reqwest::get(format!("{}/defaults", node.user))
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            assert_eq!(response.text().await.unwrap(), expected, "{vars:?}");
        }
        // Behind the same Host guard as the rest of the user API.
        let node = Node::start(&[index]).await;
        let status = reqwest::Client::new()
            .get(format!("{}/defaults", node.user))
            .header("host", "evil.test")
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(status, 421);
    }

    /// An index answering `GET /stats` with `pages` after `delay`.
    async fn stats_index(pages: u64, delay: Duration) -> String {
        serve(Router::new().route(
            "/stats",
            get(move || async move {
                tokio::time::sleep(delay).await;
                Json(IndexStats {
                    pages,
                    free_bytes: Some(1_234),
                    filters: Vec::new(),
                })
            }),
        ))
        .await
    }

    #[tokio::test]
    async fn stats_report_index_pages_configured_peers_and_filters() {
        let index = stats_index(42, Duration::ZERO).await;
        let key = || signing::encode_key(&random_key().verifying_key());
        let peers = format!(
            "http://127.0.0.1:1 high {}, http://127.0.0.1:2 high {}, http://127.0.0.1:3 low",
            key(),
            key()
        );
        let host = FiltersStub::start().await;
        let subscriptions = [host.entry("slop", "block"), host.entry("useful", "favor")];
        let node = Node::start(&[
            ("MYRIAD_INDEX_URL", &index),
            ("MYRIAD_PEERS", &peers),
            ("MYRIAD_SUBSCRIPTIONS", &subscriptions.join(",")),
        ])
        .await;
        let response = reqwest::get(format!("{}/stats", node.user)).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.text().await.unwrap(),
            r#"{"pages":42,"high_trust_peers":2,"low_trust_peers":1,"filters":2,"index_free_bytes":1234}"#
        );
    }

    #[tokio::test]
    async fn stats_leave_out_the_pages_when_the_index_does_not_answer_in_time() {
        let unused = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let down = format!("http://{}", unused.local_addr().unwrap());
        drop(unused);
        let hung = stats_index(42, STATS_TIMEOUT * 5).await;
        // An index without the route, as before it had one.
        let older = IndexStub::start(Vec::new()).await.url;
        for index in [down, hung, older] {
            let node = Node::start(&[("MYRIAD_INDEX_URL", &index)]).await;
            let started = Instant::now();
            let response = reqwest::get(format!("{}/stats", node.user)).await.unwrap();
            assert!(started.elapsed() < STATS_TIMEOUT * 3, "{index}");
            assert_eq!(response.status(), 200, "{index}");
            assert_eq!(
                response.text().await.unwrap(),
                r#"{"high_trust_peers":0,"low_trust_peers":0,"filters":0}"#,
                "{index}"
            );
        }
    }
}
