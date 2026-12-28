use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};

use crate::crawl::Crawler;
use crate::seeds::{list_seeds, remove_seed, seeds};
use crate::status::{health, status};
use crate::verify::verify;

pub(crate) fn router(crawler: Arc<Crawler>) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/status", get(status))
        .route("/seeds", post(seeds).get(list_seeds).delete(remove_seed))
        .route("/verify", post(verify))
        .with_state(crawler)
        .layer(middleware::from_fn(same_origin_only))
        // DNS-rebinding guard: `crawler-1` passes as a single-label name, as do `localhost`
        // and the loopback addresses the published port is reached by.
        .layer(middleware::from_fn(common::local_host::middleware))
}

/// Refuses requests a browser marks as coming from another site; the services calling this API
/// send no `Sec-Fetch-Site`.
async fn same_origin_only(request: Request, next: Next) -> Response {
    if common::local_host::is_cross_site(request.headers()) {
        (StatusCode::FORBIDDEN, "cross-site request").into_response()
    } else {
        next.run(request).await
    }
}

#[cfg(test)]
mod tests {
    use crate::testutil::{crawler, spawn};

    #[tokio::test]
    async fn only_local_hosts_and_same_origin_requests_are_answered() {
        let base = spawn(crawler()).await;
        let port = base.rsplit(':').next().unwrap();
        let client = reqwest::Client::new();
        let get = |host: String, site: Option<&'static str>| {
            let mut request = client.get(format!("{base}/seeds")).header("host", host);
            if let Some(site) = site {
                request = request.header("sec-fetch-site", site);
            }
            async move { request.send().await.unwrap().status().as_u16() }
        };
        for host in ["localhost", "crawler-1", "127.0.0.1"] {
            assert_eq!(get(format!("{host}:{port}"), None).await, 200, "{host}");
        }
        for site in ["same-origin", "none"] {
            assert_eq!(get("localhost".into(), Some(site)).await, 200, "{site}");
        }
        // A rebound name, and the other cases of the guard, never reach the seeds.
        for host in ["attacker.example", "attacker.example:29172", "192.168.1.5"] {
            assert_eq!(get(host.into(), None).await, 421, "{host}");
        }
        for site in ["cross-site", "same-site"] {
            assert_eq!(get("localhost".into(), Some(site)).await, 403, "{site}");
        }
        // Writes are guarded too.
        for host in ["attacker.example"] {
            let status = client
                .post(format!("{base}/seeds"))
                .header("host", host)
                .json(&serde_json::json!({"url": "https://example.org/"}))
                .send()
                .await
                .unwrap()
                .status();
            assert_eq!(status.as_u16(), 421);
            let status = client
                .delete(format!("{base}/seeds"))
                .header("host", host)
                .json(&serde_json::json!({"url": "https://example.org/"}))
                .send()
                .await
                .unwrap()
                .status();
            assert_eq!(status.as_u16(), 421);
        }
    }
}
