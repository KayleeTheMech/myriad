//! Every route of both listeners, grouped by area.

use std::sync::Arc;

use axum::{
    Router,
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};

use crate::state::Engine;
use crate::{
    community, evidence, federation, filters, issuer, local, peers, search, shares, status,
    user_filters, users,
};

/// Largest body of the user API, read before the handlers within 10 s. Its bodies are a page
/// URL, a filter or maintainer name, a user's login fields, or browser-signed tags, forwarded by
/// the web from forms it took within the same size.
pub const MAX_USER_BODY_BYTES: usize = 64 * 1024;

/// The user API on 29173; peers never reach it (D0011).
pub fn user_router(engine: Arc<Engine>) -> Router {
    let router = Router::new()
        // Search and node status.
        .route("/search", get(search::search))
        .route("/health", get(status::health))
        .route("/defaults", get(status::defaults))
        .route("/stats", get(status::stats))
        // Filters.
        .route("/filters", get(filters::filter_set))
        .route("/filters/holders", get(filters::holders))
        .route("/filters/subscribed", get(local::subscribed))
        .route("/filters/{filter}/bloom", get(filters::bloom))
        // Peers and community.
        .route("/peers", get(peers::list))
        .route("/revocations", get(community::held))
        .route("/community/status", get(community::status))
        .route("/community/adopt", post(community::adopt))
        // Tags and the allowlist.
        .route("/tags", post(local::tag))
        .route("/tags/pending", get(local::pending))
        .route("/tags/submit", post(local::submit))
        .route("/allowlist", post(local::allowlist))
        // Users and their own subscriptions.
        .route("/users", get(users::info))
        .route("/users/register", post(users::register))
        .route("/users/login", post(users::login))
        .route("/users/storage", post(users::storage))
        .route("/users/recertify", post(users::recertify))
        .route("/users/password", post(users::password))
        .route(
            "/users/subscriptions",
            get(user_filters::subscriptions).post(user_filters::subscribe),
        )
        .route("/users/subscriptions/remove", post(user_filters::remove))
        .route("/users/subscriptions/preview", get(user_filters::preview))
        // The dashboard's users with outside filters, and the bar (D0060).
        .route("/users/outside", get(user_filters::outside_users))
        .route("/users/outside/bar", post(user_filters::bar))
        .with_state(engine.clone());
    // Up to 1,000 page ids for the node's filters service (D0055).
    let evidence = Router::new()
        .route("/evidence", post(evidence::gather))
        .with_state(engine.clone());
    // Up to 1,000 shared seeds from the node's crawler (D0033).
    let crawl_share = Router::new()
        .route("/crawl/share", post(shares::share))
        .with_state(engine);
    // Bodies are read only once both guards have passed.
    common::limits::limit_body(router, MAX_USER_BODY_BYTES)
        .merge(common::limits::limit_body(
            evidence,
            common::federation::MAX_EVIDENCE_BODY_BYTES,
        ))
        .merge(common::limits::limit_body(
            crawl_share,
            common::shares::MAX_OFFER_BYTES,
        ))
        .layer(middleware::from_fn(same_origin_only))
        // DNS-rebinding guard (`engine-1` passes as a single-label name). The federation
        // listener is reached by LAN addresses and has no such check.
        .layer(middleware::from_fn(common::local_host::middleware))
}

/// The listener for other nodes, `MYRIAD_FEDERATION_BIND`. Bodies are read whole before the
/// handlers, bounded in size and time (D0016).
pub fn federation_router(engine: Arc<Engine>) -> Router {
    let router = Router::new()
        .route("/federation/search", post(federation::search))
        .route("/federation/info", post(federation::info))
        .route("/federation/certificates", post(issuer::certificates))
        .route("/federation/revocations", post(community::revocations))
        .route("/federation/crawl-offer", post(shares::offer))
        .with_state(engine.clone());
    // Up to 1,000 page ids, more than a search body (D0055).
    let known = Router::new()
        .route("/federation/known", post(evidence::known))
        .with_state(engine);
    common::limits::limit_body(router, federation::MAX_BODY_BYTES)
        .merge(common::limits::limit_body(known, evidence::MAX_BODY_BYTES))
        .layer(middleware::from_fn(federation::announce_protocol))
}

/// Refuses requests a browser marks as coming from another site: an image tag on any web page
/// can point at `http://localhost:29173/search?q=…`, passes the Host check, and would make this
/// node send a query of that page's choosing to its peers. The services calling the user API
/// send no `Sec-Fetch-Site`; a URL typed into the browser sends `none`.
async fn same_origin_only(request: axum::extract::Request, next: middleware::Next) -> Response {
    if common::local_host::is_cross_site(request.headers()) {
        (StatusCode::FORBIDDEN, "cross-site request").into_response()
    } else {
        next.run(request).await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::testutil::*;

    #[tokio::test]
    async fn the_user_api_answers_local_and_single_label_hosts_only() {
        let node = Node::start(&[("MYRIAD_INDEX_URL", "http://127.0.0.1:1")]).await;
        let port = node.user.rsplit(':').next().unwrap().to_owned();
        let client = reqwest::Client::new();
        let status = async |url: &str, host: &str| {
            let request = client.get(url).header("host", host);
            request.send().await.unwrap().status().as_u16()
        };
        let health = format!("{}/health", node.user);
        let local_port = format!("127.0.0.1:{port}");
        let localhost_port = format!("localhost:{port}");
        for host in [
            local_port.as_str(),
            localhost_port.as_str(),
            "localhost",
            "LocalHost:29173",
            "127.0.0.1",
            "[::1]",
            "[::1]:29173",
            "engine-1",
            "engine-1:29173",
        ] {
            assert_eq!(status(&health, host).await, 200, "{host}");
        }
        for host in [
            "evil.test",
            "evil.test:29173",
            "rebind.attacker.example:29173",
            "engine-1.:29173",
            "127.0.0.2:29173",
            "192.168.1.20:29173",
            "[::2]:29173",
            "[::1]x",
            "[::1]:",
            "localhost:",
            "localhost:x",
            "localhost:29173:1",
            "",
        ] {
            assert_eq!(status(&health, host).await, 421, "{host:?}");
        }
        // Refused before the handler: nothing is stored.
        let response = client
            .post(format!("{}/allowlist", node.user))
            .header("host", "evil.test:29173")
            .json(&serde_json::json!({ "url": "http://b.test/1" }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 421);
        assert!(node.engine.local.lock().unwrap().allowlist.is_empty());

        // No Host at all, as HTTP/1.0 allows.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(node.user.trim_start_matches("http://"))
            .await
            .unwrap();
        stream
            .write_all(b"GET /health HTTP/1.0\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).await.unwrap();
        assert!(answer.starts_with("HTTP/1.0 421"), "{answer}");

        // The federation listener is reached by LAN addresses and checks no Host.
        let response = reqwest::Client::new()
            .post(format!("{}/federation/search", node.federation))
            .header("host", "192.168.1.20:29174")
            .header(common::signing::PROTOCOL_HEADER, common::signing::PROTOCOL)
            .body(fresh("a"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            401,
            "unsigned, but not refused for its Host"
        );
    }

    #[tokio::test]
    async fn requests_a_browser_marks_as_cross_site_reach_neither_index_nor_peers() {
        let index = IndexStub::start(vec![result(1)]).await;
        let peer_index = IndexStub::start(vec![result(2)]).await;
        let peer = Node::start(&[("MYRIAD_INDEX_URL", &peer_index.url)]).await;
        let node = Node::start(&[
            ("MYRIAD_INDEX_URL", &index.url),
            ("MYRIAD_PEERS", &peer.entry("high", true)),
        ])
        .await;
        let client = reqwest::Client::new();
        let status = async |site: Option<&str>| {
            let mut request = client.get(format!("{}/search?q=chosen", node.user));
            if let Some(site) = site {
                request = request.header("sec-fetch-site", site);
            }
            request.send().await.unwrap().status().as_u16()
        };
        for site in ["cross-site", "same-site", "other"] {
            assert_eq!(status(Some(site)).await, 403, "{site}");
        }
        assert_eq!(index.searches.load(Ordering::SeqCst), 0);
        assert_eq!(peer_index.searches.load(Ordering::SeqCst), 0);
        for site in [None, Some("none"), Some("same-origin")] {
            assert_eq!(status(site).await, 200, "{site:?}");
        }
    }

    #[tokio::test]
    async fn user_api_bodies_over_the_limit_are_413_before_the_handler() {
        let node = Node::start(&[("MYRIAD_INDEX_URL", "http://127.0.0.1:1")]).await;
        // Padded with a field the handler ignores, to exactly the limit and one byte over.
        let allow = async |url: &str, size: usize| {
            let bare = format!(r#"{{"url":"{url}","pad":""}}"#).len();
            let pad = "a".repeat(size - bare);
            let response = reqwest::Client::new()
                .post(format!("{}/allowlist", node.user))
                .header("content-type", "application/json")
                .body(format!(r#"{{"url":"{url}","pad":"{pad}"}}"#))
                .send()
                .await
                .unwrap();
            response.status().as_u16()
        };
        assert_eq!(allow("http://b.test/1", MAX_USER_BODY_BYTES).await, 204);
        assert_eq!(allow("http://c.test/1", MAX_USER_BODY_BYTES + 1).await, 413);
        let allowlist = node.engine.local.lock().unwrap().allowlist.clone();
        assert_eq!(allowlist.len(), 1);
        assert!(allowlist.iter().all(|id| id.contains("b.test")));
    }
}
