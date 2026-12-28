//! `POST /federation/search` and the admission checks of every route other nodes reach (D0011).
//!
//! Neither the query nor the remote address is ever logged (D0006).

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::VerifyingKey;
use serde::Serialize;
use serde::de::DeserializeOwned;

use common::limits::{address_key, client_address};
use common::{
    FederationAnswer, FederationRequest, FederationResult, MAX_REQUEST_FILTERS, NodeInfo, Stamp,
    signing,
};

use crate::search::{MAX_QUERY_BYTES, query_index};
use crate::state::Engine;
use crate::{community, keys, metadata, peer_filters, peers, search, status};

/// Most results in one answer, and fetched from the local index. More than the merged results
/// shown, so the merge sees deeper ranks of every source.
pub const MAX_RESULTS: usize = 100;
const MAX_CLOCK_SKEW_SECS: u64 = 60;
/// A `sent_at` passes the clock check for 121 s of wall time (±60 s in whole seconds); a nonce
/// is held at least this long, so a replay is refused for as long as it is fresh.
const NONCE_WINDOW: Duration = Duration::from_secs(2 * MAX_CLOCK_SKEW_SECS + 2);
/// Bounds the memory of the nonce store. When full, requests get 503: replays could no longer
/// be detected, and the cause is the node's load, not one client.
const MAX_NONCES: usize = 100_000;
/// Largest body the federation listener reads (D0016): a query of `MAX_QUERY_BYTES`,
/// each byte JSON-escaped to at most six (`\u0001`), the other fields, and `MAX_REQUEST_FILTERS`
/// filters of under 160 bytes each (a 43-character key, a 64-character name). Larger is 413.
pub const MAX_BODY_BYTES: usize = 6 * MAX_QUERY_BYTES + 1024 + MAX_REQUEST_FILTERS * 160;
/// Open federation connections from one address. A peer needs a few at a time; the cap stops
/// one client from holding all of the listener's 512 (D0016).
pub const CONNECTIONS_PER_ADDRESS: usize = 32;

/// Nonces of the current and the previous window. Rotating drops the older set whole, so a check
/// costs O(1) amortised; a nonce is held between one and two windows.
pub struct Nonces {
    current: HashSet<String>,
    previous: HashSet<String>,
    rotated_at: Instant,
}

#[derive(Debug, PartialEq)]
enum NonceCheck {
    First,
    Replayed,
    Full,
}

impl Default for Nonces {
    fn default() -> Nonces {
        Nonces {
            current: HashSet::new(),
            previous: HashSet::new(),
            rotated_at: Instant::now(),
        }
    }
}

impl Nonces {
    fn check(&mut self, nonce: &str, now: Instant) -> NonceCheck {
        if self.holds(nonce, now) {
            NonceCheck::Replayed
        } else if self.current.len() + self.previous.len() >= MAX_NONCES {
            NonceCheck::Full
        } else {
            self.current.insert(nonce.to_owned());
            NonceCheck::First
        }
    }

    /// Whether `nonce` is held, without storing it.
    fn holds(&mut self, nonce: &str, now: Instant) -> bool {
        self.rotate(now);
        self.current.contains(nonce) || self.previous.contains(nonce)
    }

    fn rotate(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.rotated_at);
        if elapsed >= NONCE_WINDOW {
            // Every nonce of `current` arrived before `rotated_at + NONCE_WINDOW`.
            self.previous = std::mem::take(&mut self.current);
            if elapsed >= 2 * NONCE_WINDOW {
                self.previous.clear();
            }
            self.rotated_at = now;
        }
    }
}

/// `POST /federation/search`: the node's own index's answer, signed.
pub async fn search(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (signer, request): (_, FederationRequest) = match admit(&engine, remote, &headers, &body) {
        Ok(admitted) => admitted,
        Err(refusal) => return refusal.into_response(),
    };
    // After admission, so an over-long query or a malformed filter uses up its signer's budget
    // like any other. Status only, as every refusal on this port.
    if request.query.len() > MAX_QUERY_BYTES
        || request
            .filters
            .as_ref()
            .is_some_and(|f| !peer_filters::valid(f))
    {
        return StatusCode::BAD_REQUEST.into_response();
    }
    // Named filters replace this node's own favor and disfavor selections for this search (row
    // 65); with none named, the index applies its own.
    let resolved =
        (request.filters.as_ref()).map(|f| peer_filters::resolve_all(&engine, f, &signer));
    let choice = resolved.as_deref().map(peer_filters::choice);
    let index_url = search::with_choice(&engine.index_search_url, choice.as_ref());
    let local = match query_index(&engine.http, &index_url, &request.query).await {
        Ok(response) => response,
        // No answer rather than an empty one, which the asking node would cache as this node
        // holding nothing; it shows the peer as `error` instead.
        Err((_, err)) => {
            tracing::warn!("index request failed: {err}");
            return StatusCode::BAD_GATEWAY.into_response();
        }
    };
    let answer = FederationAnswer {
        nonce: request.nonce,
        or_fallback: local.or_fallback,
        filters: resolved.map(|resolved| peer_filters::report(resolved, &local.unheld)),
        results: local
            .results
            .into_iter()
            .take(MAX_RESULTS)
            .zip(1..)
            .map(|(result, rank)| FederationResult {
                title: result.title,
                url: result.url,
                snippet: result.snippet,
                rank,
            })
            .collect(),
    };
    signed(&engine, &answer)
}

/// `POST /federation/info`: this node's description, admitted and signed like a search (D0069).
/// The body is a [`Stamp`] alone.
pub async fn info(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let stamp: Stamp = match admit(&engine, remote, &headers, &body) {
        Ok((_, stamp)) => stamp,
        Err(refusal) => return refusal.into_response(),
    };
    let subscribes = {
        let subscribed = engine.filters.read().unwrap();
        let described = subscribed.iter().map(|f| metadata::described(&engine, f));
        described.collect()
    };
    // The node's own filters service, by its verified index: its key lets a peer's users
    // subscribe to these filters when this node is high trust to that peer (D0059, D0078).
    let (hosts, filters_key) = match engine.hosted.lock().unwrap().as_ref() {
        Some(index) => (index.filters.clone(), Some(index.host_key.clone())),
        None => (Vec::new(), None),
    };
    // The public URL where the engine reaches the service at an internal one (D0067).
    let filters_url = filters_key.as_ref().and_then(|_| {
        let config = &engine.config;
        let url = (config.public_filters_url.as_ref()).or(config.hosted_filters_url.as_ref())?;
        Some(url.as_str().trim_end_matches('/').to_owned())
    });
    let info = NodeInfo {
        nonce: stamp.nonce,
        key: engine.public_key.clone(),
        protocol: signing::PROTOCOL,
        pages: status::index_pages(&engine).await,
        hosts,
        filters_key,
        filters_url,
        subscribes,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        uptime_secs: engine.started.elapsed().as_secs(),
        // Signed with the certified key, so siblings see who holds it (D0067).
        certificate: community::own_certificate(&engine),
    };
    signed(&engine, &info)
}

/// The checks every federation route makes before acting (D0011, D0012, D0070):
/// per-IP limit, signature, body, clock, recipient, nonce, suspension and
/// `MYRIAD_ANSWER_FROM`, per-key and unknown-keys limits. The signer and the body, or the refusal.
pub fn admit<T: DeserializeOwned>(
    engine: &Engine,
    remote: SocketAddr,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(VerifyingKey, T), StatusCode> {
    // Checked before the signature, so floods from one address cost no verification.
    let client = client_address(remote.ip(), headers, &engine.config.trusted_proxies);
    if engine.per_ip.check_key(&address_key(client)).is_err() {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    // Another major, or no header (every node sends it since the protocol began at 1), is not
    // read: its fields may mean something else. The answer's own header names ours.
    if !signing::same_protocol(headers) {
        return Err(StatusCode::UPGRADE_REQUIRED);
    }
    let Some(key) = keys::signed_by(headers, body) else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let (Ok(request), Ok(stamp)) = (
        serde_json::from_slice::<T>(body),
        serde_json::from_slice::<Stamp>(body),
    ) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    if URL_SAFE_NO_PAD
        .decode(&stamp.nonce)
        .map_or(true, |nonce| nonce.len() != 16)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Stale and replayed requests are refused like unsigned ones: neither proves a fresh sender.
    // Checked before the per-key limits, so a replayed request cannot use up its signer's budget.
    if peers::unix_now().abs_diff(stamp.sent_at) > MAX_CLOCK_SKEW_SECS {
        return Err(StatusCode::UNAUTHORIZED);
    }
    // A request bound to another node was passed on, or its sender holds a wrong key for this
    // node. 421 rather than 401, so the sender can tell a key mismatch from a clock problem.
    if stamp
        .to
        .is_some_and(|to| signing::decode_key(&to) != Some(engine.key.verifying_key()))
    {
        return Err(StatusCode::MISDIRECTED_REQUEST);
    }
    if engine
        .nonces
        .lock()
        .unwrap()
        .holds(&stamp.nonce, Instant::now())
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let known = peers::is_known_key(engine, &key);
    if peers::is_suspended_key(engine, &key) || (engine.config.answer_from_peers_only && !known) {
        return Err(StatusCode::FORBIDDEN);
    }
    if engine.per_key.check_key(key.as_bytes()).is_err()
        || (!known && engine.unknown_keys.check().is_err())
    {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    // Stored only now, so refused requests cannot fill the store. Checked again, since a copy of
    // this request may have passed the limits meanwhile.
    let checked = engine
        .nonces
        .lock()
        .unwrap()
        .check(&stamp.nonce, Instant::now());
    match checked {
        NonceCheck::First => Ok((key, request)),
        NonceCheck::Replayed => Err(StatusCode::UNAUTHORIZED),
        NonceCheck::Full => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

/// `value` as JSON, signed by the node key in the answer's headers.
pub fn signed(engine: &Engine, value: &impl Serialize) -> Response {
    let body = serde_json::to_vec(value).expect("derived Serialize of strings and numbers");
    let [signed_key, signature, _] = keys::sign(&engine.key, &body);
    (
        [
            (header::CONTENT_TYPE.as_str(), "application/json".to_owned()),
            signed_key,
            signature,
        ],
        body,
    )
        .into_response()
}

/// Adds `Myriad-Protocol` to every answer of the federation listener, refusals and the
/// listener's own 413 and 408 included, so a peer on another major sees ours whatever it asked.
pub async fn announce_protocol(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        signing::PROTOCOL_HEADER,
        header::HeaderValue::from(signing::PROTOCOL),
    );
    response
}

#[cfg(test)]
mod tests;
