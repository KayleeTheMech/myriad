//! `POST /federation/crawl-offer` for high-trust peers and `POST /crawl/share` for the node's
//! own crawler.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};

use common::Stamp;
use common::shares::{CrawlOffer, OfferAnswer};

use super::{current_share, offered};
use crate::federation;
use crate::peers;
use crate::state::Engine;

/// `POST /federation/crawl-offer`: this node's live offer, signed, for a peer that is high trust
/// now. The body is a [`Stamp`], admitted like a search. Any other signer gets 403 with an empty
/// body, as an unknown key under `MYRIAD_ANSWER_FROM=peers` does (D0033).
pub async fn offer(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (signer, stamp): (_, Stamp) = match federation::admit(&engine, remote, &headers, &body) {
        Ok(admitted) => admitted,
        Err(refusal) => return refusal.into_response(),
    };
    if !super::sharing_peers(&engine)
        .iter()
        .any(|&(_, key)| key == signer)
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let answer = OfferAnswer {
        nonce: stamp.nonce,
        key: engine.public_key.clone(),
        offer: offered(&engine, peers::unix_now()),
    };
    federation::signed(&engine, &answer)
}

/// `POST /crawl/share` on the user API: the crawler's offer in, its share out. 400 for an offer
/// over the bounds or with a seed that is no http(s) URL, 429 while a changed set of offers was
/// split less than a second ago.
///
/// No login: like every user-API route it is reachable only on loopback and the compose
/// network, behind the local-host and same-origin guards of `routes::user_router`.
pub async fn share(State(engine): State<Arc<Engine>>, Json(offer): Json<CrawlOffer>) -> Response {
    if let Some(problem) = offer.problem() {
        return (StatusCode::BAD_REQUEST, problem).into_response();
    }
    let now = peers::unix_now();
    engine.shares.lock().unwrap().own = Some((offer, now));
    match current_share(&engine, now).await {
        Some(share) => Json(share).into_response(),
        None => (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "1")],
            "the split was computed a moment ago",
        )
            .into_response(),
    }
}
