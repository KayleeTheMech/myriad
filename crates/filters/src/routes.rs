//! Every route of both listeners, in one place.

use std::io;
use std::sync::Arc;

use axum::{
    Router, middleware,
    routing::{get, post, put},
};

use crate::state::Filters;
use crate::{classifier, community, handover, maintainer, release, status, tags};

/// Serves port 29175 on `listener`, open to the internet: at most `connections_per_address`
/// connections per address (the cap stops one client from holding all of the listener's 512, as
/// on the engine's federation port), trusted proxies exempt.
pub async fn serve_public(
    filters: Arc<Filters>,
    listener: tokio::net::TcpListener,
) -> io::Result<()> {
    let trusted = filters.config.trusted_proxies.clone();
    let cap = filters.config.connections_per_address;
    let policy = filters.config.client_policy.clone();
    let router = public_router(filters);
    common::serve_behind_proxy(router, listener, cap, trusted, policy).await
}

/// Port 29175: what engines reach. Bodies are read within the listener limits' body timeout and
/// [`tags::MAX_TAG_BYTES`]; only `POST /tags` takes one.
pub fn public_router(filters: Arc<Filters>) -> Router {
    let router = Router::new()
        .route("/health", get(status::health))
        .route("/tags", post(tags::submit))
        .route("/filters", get(status::filter_index))
        .route("/filters/{filter}/manifest", get(release::manifest))
        .route("/filters/{filter}/bloom", get(release::bloom))
        .with_state(filters);
    common::limits::limit_body(router, tags::MAX_TAG_BYTES)
}

/// Port 29176: the maintainer's. Every route but `/health` needs the bearer token from
/// `$MYRIAD_DATA_DIR/maintainer.token`, since other nodes' engines can reach this port in compose.
/// Bodies keep axum's 2 MiB default and are read only after the token check, so reference sets
/// of that size fit and a client without the token cannot make the service buffer one.
/// `POST /classifier/{filter}` takes the classifier's token instead.
pub fn maintainer_router(filters: Arc<Filters>) -> Router {
    let classifier = common::limits::limit_body(
        Router::new()
            .route("/classifier/{filter}", post(classifier::add))
            .route_layer(middleware::from_fn_with_state(
                filters.clone(),
                classifier::authorize,
            ))
            .with_state(filters.clone()),
        classifier::MAX_BODY_BYTES,
    );
    Router::new()
        .route(
            "/filters/{filter}/reference",
            put(maintainer::put_reference),
        )
        .route("/filters/{filter}/entries", get(maintainer::entries))
        .route("/filters", post(maintainer::create_filter))
        .route("/filters/all", get(maintainer::all_filters))
        .route("/filters/{filter}/retire", post(maintainer::retire_filter))
        .route("/filters/{filter}/reopen", post(maintainer::reopen_filter))
        .route("/filters/{filter}/meta", put(maintainer::put_meta))
        .route(
            "/community/revoked-pins",
            get(community::revoked_pins_route),
        )
        .route(
            "/filters/{filter}/record",
            get(handover::export).post(handover::import),
        )
        .route("/taggers", put(maintainer::put_tagger))
        .route("/bans", post(maintainer::ban))
        .route("/review", get(maintainer::review))
        .route("/review/dismiss", post(maintainer::dismiss))
        .route("/review/accept", post(maintainer::accept))
        .route("/reopen", post(maintainer::reopen))
        .route("/release", post(maintainer::release))
        .route_layer(middleware::from_fn_with_state(
            filters.clone(),
            maintainer::authorize,
        ))
        // Added after the layer, so it needs no token.
        .route("/health", get(status::health))
        .with_state(filters)
        .merge(classifier)
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    use super::*;
    use crate::testutil::Service;

    // Multi-threaded: the blocking reads below must not stop the listener's task.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_public_listener_answers_503_over_the_address_cap() {
        const CAP: usize = 4;
        let service = Service::start(&[("MYRIAD_CONNECTIONS_PER_ADDRESS", "4")]).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve_public(service.filters.clone(), listener));
        // Each holds a slot with an unfinished head, well within the head deadline.
        let mut held = Vec::new();
        for _ in 0..CAP {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream.write_all(b"GET /health HTTP/1.1\r\n").unwrap();
            held.push(stream);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut extra = TcpStream::connect(addr).unwrap();
        extra
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let _ = extra.write_all(b"GET /health HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
        let mut answer = Vec::new();
        let _ = extra.read_to_end(&mut answer);
        assert!(answer.starts_with(b"HTTP/1.1 503"), "{answer:?}");
        // A slot freed by a closing connection is taken again.
        drop(held);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut again = TcpStream::connect(addr).unwrap();
        again
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        again
            .write_all(b"GET /health HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut answer = Vec::new();
        again.read_to_end(&mut answer).unwrap();
        assert!(answer.starts_with(b"HTTP/1.1 200"), "{answer:?}");
    }
}
