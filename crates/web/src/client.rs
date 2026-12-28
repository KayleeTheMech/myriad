//! The address of the client being served, for the rate limits and for the engine's own
//! per-client limits.

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    extract::{ConnectInfo, Request, State},
    middleware::Next,
    response::Response,
};

use common::limits::{Network, client_address};

tokio::task_local! {
    /// The client of the request being handled (D0065), set by [`client_scope`] for the
    /// whole handler, so every engine request can forward it without each handler passing it.
    static CLIENT: IpAddr;
}

/// Finds the client's address: the socket's, or `X-Forwarded-For` behind a trusted proxy of
/// `MYRIAD_TRUSTED_PROXIES` (the TLS proxy), so a client cannot name its own address.
pub(crate) async fn client_scope(
    State(trusted): State<Arc<Vec<Network>>>,
    request: Request,
    next: Next,
) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    match peer {
        Some(peer) => {
            let ip = client_address(peer, request.headers(), &trusted);
            CLIENT.scope(ip, next.run(request)).await
        }
        None => next.run(request).await,
    }
}

/// The address of the client being served; `None` outside a request or on a listener that
/// gives no peer address (tests serving the router bare).
pub(crate) fn client() -> Option<IpAddr> {
    CLIENT.try_with(|ip| *ip).ok()
}

/// Sends the client's address to the engine, which limits account requests per client and
/// reads the header only from the web's address (its `MYRIAD_TRUSTED_PROXIES`).
pub(crate) fn forward_client(request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    match client() {
        Some(ip) => request.header("x-forwarded-for", ip.to_string()),
        None => request,
    }
}
