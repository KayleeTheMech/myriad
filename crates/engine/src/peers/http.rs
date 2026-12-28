//! The signed-request client every federation call to a peer goes through, and bounded reads of
//! HTTP answers, from peers and from the node's own services.

use std::fmt;

use axum::http::{StatusCode, header};
use ed25519_dalek::VerifyingKey;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use common::limits::read_bounded;
use common::{PeerOutcome, Stamp, signing};

use super::peer_state::{note_protocol, unix_now};
use crate::keys;
use crate::state::Engine;

/// Why a request to a peer produced no hits.
pub(super) enum Failure {
    /// No HTTP response; the peer backs off.
    Unreachable,
    /// The peer answered 429; it is left alone briefly.
    RateLimited,
    Refused(PeerOutcome),
}

/// Why a signed request to a peer has no answer.
#[derive(Debug)]
pub enum Refused {
    /// No HTTP response.
    Unreachable(reqwest::Error),
    /// A status other than success.
    Status(reqwest::StatusCode),
    /// The body was cut off or over the limit.
    Body,
    /// The body is not signed in the headers.
    BadSignature,
    /// Not the expected answer type, or the answer to another request.
    NotAnswer,
    /// Signed by another key than the expected one, or naming another key than its signer.
    KeyMismatch(String),
    /// The peer announces another protocol major (its header's text), or `none`.
    Incompatible(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::Unreachable(err) => write!(f, "request failed: {err}"),
            Refused::Status(status) => write!(f, "answered {status}"),
            Refused::Body => f.write_str("answer cut off or over the limit"),
            Refused::BadSignature => f.write_str("answer without a valid signature"),
            Refused::NotAnswer => f.write_str("answer is not one to this request"),
            Refused::KeyMismatch(signer) => write!(f, "answer signed by unexpected {signer}"),
            Refused::Incompatible(announced) => {
                write!(
                    f,
                    "answer announces protocol {announced}, not {}",
                    signing::PROTOCOL
                )
            }
        }
    }
}

impl Refused {
    /// A peer that is down, or refuses as a matter of course, repeats this on every poll.
    pub fn is_routine(&self) -> bool {
        matches!(
            self,
            Refused::Unreachable(_) | Refused::Status(_) | Refused::Incompatible(_)
        )
    }
}

/// The fields every signed answer is checked by: the request's nonce, and the answering key where
/// the answer names one.
#[derive(Deserialize)]
struct Echo {
    nonce: String,
    key: Option<String>,
}

/// Peer `i`'s answer on `/federation/<route>` to the body `request` builds around a fresh stamp:
/// signed by `node` key in the headers, `to` set to `expected` when known; the answer read within
/// `limit` bytes, header-signed, of type `T`, echoing the nonce, naming no key but its signer's,
/// and signed by `expected` when known. The answer and its signer.
pub async fn signed_request<B: Serialize, T: DeserializeOwned>(
    engine: &Engine,
    i: usize,
    route: &str,
    expected: Option<VerifyingKey>,
    request: impl FnOnce(Stamp) -> B,
    limit: usize,
) -> Result<(VerifyingKey, T), Refused> {
    let peer = &engine.config.peers[i];
    let nonce = signing::nonce();
    let body = serde_json::to_vec(&request(Stamp {
        sent_at: unix_now(),
        nonce: nonce.clone(),
        to: expected.map(|key| signing::encode_key(&key)),
    }))
    .expect("derived Serialize of strings and numbers");
    let url = peer.endpoint.join(route).expect("a relative path joins");
    let mut builder = engine
        .http
        .post(url)
        .header(header::CONTENT_TYPE, "application/json");
    for (name, value) in keys::sign(&engine.key, &body) {
        builder = builder.header(name, value);
    }
    let response = builder.body(body).send().await;
    let response = response.map_err(|err| Refused::Unreachable(err.without_url()))?;
    // Every answer of a node on our protocol carries the header, refusals too. Another value is
    // incompatible whatever the status; none is, for an answer or a 426, since a node recreated
    // for this protocol always sends it. A status without the header (a proxy's 502) stays a status.
    let announced = signing::announced_protocol(response.headers());
    let status = response.status();
    if !signing::same_protocol(response.headers())
        && (announced.is_some() || status.is_success() || status == StatusCode::UPGRADE_REQUIRED)
    {
        let announced = announced.unwrap_or_else(|| "none".to_owned());
        note_protocol(engine, i, Some(announced.clone()));
        return Err(Refused::Incompatible(announced));
    }
    if !status.is_success() {
        return Err(Refused::Status(status));
    }
    let headers = response.headers().clone();
    let body = read_bounded(response, limit as u64)
        .await
        .map_err(|_| Refused::Body)?;
    let signer = keys::signed_by(&headers, &body).ok_or(Refused::BadSignature)?;
    let (Ok(answer), Ok(echo)) = (
        serde_json::from_slice::<T>(&body),
        serde_json::from_slice::<Echo>(&body),
    ) else {
        return Err(Refused::NotAnswer);
    };
    if echo.nonce != nonce {
        return Err(Refused::NotAnswer);
    }
    let encoded = signing::encode_key(&signer);
    let named = echo.key.is_some_and(|key| key != encoded);
    if named || expected.is_some_and(|expected| expected != signer) {
        return Err(Refused::KeyMismatch(encoded));
    }
    note_protocol(engine, i, None);
    Ok((signer, answer))
}

/// A successful answer's JSON body of at most `limit` bytes; `None` for another status, a larger
/// or cut-off body, or other JSON. Also for the node's own services, so none can make the
/// engine hold an unbounded answer.
pub async fn read_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
    limit: usize,
) -> Option<T> {
    if !response.status().is_success() {
        return None;
    }
    let body = read_bounded(response, limit as u64).await.ok()?;
    serde_json::from_slice(&body).ok()
}
