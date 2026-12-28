//! The community's routes: the root's list, with renewals, for members, and a member's view of
//! its community on the user API. Siblings read a member's certificate from its `/federation/info`.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use common::community::normalize_address;
use common::{CertificateRole, MemberRequest, RevocationList, RevocationsAnswer, signing};

use super::member::own_certificate;
use super::root::root_list;
use crate::federation;
use crate::state::Engine;

/// `POST /federation/revocations` at the root: the signed list, for a caller that signs the
/// request with a key the root certified as a node, valid today and not revoked (D0074); with
/// `renew`, also a fresh node certificate for the same key, without an invite. Other nodes
/// answer 404.
pub async fn revocations(
    State(engine): State<Arc<Engine>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (request, list) = match admit_member(&engine, remote, &headers, &body) {
        Ok(admitted) => admitted,
        Err(refusal) => return *refusal,
    };
    let certificate = request.renew.then(|| {
        tracing::info!("node certificate renewed");
        let key = &request.certificate.tagger_key;
        // The address is kept unless the member names a new one (a move); `admit_member` has
        // checked its form.
        let address = request
            .address
            .as_deref()
            .and_then(normalize_address)
            .or_else(|| request.certificate.address.clone());
        signing::certify_node(&engine.key, key, common::today(), address)
    });
    Json(RevocationsAnswer { list, certificate }).into_response()
}

/// Body of `POST /community/adopt`.
#[derive(serde::Deserialize)]
pub struct Adopt {
    pub filter: String,
}

/// `POST /community/adopt` on the user API, for the maintainer dashboard (D0061, "Adopt"): at
/// the root, signs a new order for block filter `filter` with this node's filters service first
/// and the order in force behind it, so this node releases it from now on. 409 at a member (its
/// operator asks the root's, PQ27) or without a hosted filters service, 404 for a filter without
/// a delegation.
pub async fn adopt(State(engine): State<Arc<Engine>>, Json(request): Json<Adopt>) -> Response {
    if !engine.is_root() {
        let refusal = "only the root signs holder orders; ask its operator to run engine delegate";
        return (StatusCode::CONFLICT, refusal).into_response();
    }
    let delegations = super::delegations(&engine);
    let Some(current) = common::community::holder(&delegations, &request.filter) else {
        return (StatusCode::NOT_FOUND, "no delegation of this filter").into_response();
    };
    let own_key = engine
        .hosted
        .lock()
        .unwrap()
        .as_ref()
        .map(|index| index.host_key.clone());
    let config = &engine.config;
    let own_url = config
        .public_filters_url
        .as_ref()
        .or(config.hosted_filters_url.as_ref());
    let (Some(own_key), Some(own_url)) = (own_key, own_url) else {
        let refusal = "this node hosts no filters service whose index it has read";
        return (StatusCode::CONFLICT, refusal).into_response();
    };
    let mut order = vec![(own_key.as_str(), own_url.as_str())];
    order.extend(
        current
            .holders()
            .into_iter()
            .filter(|(key, _)| *key != own_key),
    );
    // `delegate` keeps the compromised marks of the order in force.
    match super::delegate(config, &request.filter, &order, &[]) {
        Ok(delegation) => {
            tracing::warn!(
                "filter {}: adopted, this node holds it first",
                delegation.filter
            );
            Json(delegation).into_response()
        }
        Err(err) => (StatusCode::BAD_REQUEST, err).into_response(),
    }
}

/// `GET /community/status` on the user API: the count of unverified revocation answers.
pub async fn status(State(engine): State<Arc<Engine>>) -> Json<common::community::CommunityStatus> {
    let own = own_certificate(&engine);
    let held = engine.revocations.lock().unwrap();
    Json(common::community::CommunityStatus {
        is_root: engine.is_root(),
        certificate_expires: own.as_ref().map(|c| c.expires),
        certificate_address: own.as_ref().and_then(|c| c.address.clone()),
        renewal_due: own
            .as_ref()
            .map(|c| super::member::renewal_due_day(c.expires)),
        renewal_failed_last: held.renewal_failed,
        unverified_revocation_answers: held.unverified,
        unverified_revocation_last: held.unverified_last,
        revoked_still_polling: held
            .still_polling
            .iter()
            .map(
                |(key, count, last)| common::community::RevokedStillPolling {
                    fingerprint: key.chars().take(8).collect(),
                    count: *count,
                    last: *last,
                },
            )
            .collect(),
    })
}

/// `GET /revocations` on the user API, for the node's filters service: the root's own list at the
/// root, else the latest list taken from it; 404 before there is one.
pub async fn held(State(engine): State<Arc<Engine>>) -> Response {
    if engine.is_root() {
        return match root_list(&engine) {
            Ok(list) => Json(list).into_response(),
            Err(err) => {
                tracing::error!("{err}");
                (StatusCode::INTERNAL_SERVER_ERROR, "the engine failed").into_response()
            }
        };
    }
    match engine.revocations.lock().unwrap().list.clone() {
        Some(list) => Json(list).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            "no revocation list taken from the root yet",
        )
            .into_response(),
    }
}

/// The root's checks of a [`MemberRequest`]: admitted like a search, and its certificate a
/// node certificate this root issued for the key that signed the request, valid today, not
/// revoked. The request and the root's list, or the refusal (404 at other nodes).
fn admit_member(
    engine: &Engine,
    remote: SocketAddr,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(MemberRequest, RevocationList), Box<Response>> {
    if !engine.is_root() {
        return Err(Box::new(StatusCode::NOT_FOUND.into_response()));
    }
    let (signer, request): (_, MemberRequest) = federation::admit(engine, remote, headers, body)
        .map_err(|status| Box::new(status.into_response()))?;
    let certificate = &request.certificate;
    let member = certificate.issuer_key == engine.public_key
        && signing::decode_key(&certificate.tagger_key) == Some(signer)
        && certificate.issuer_certificate.is_none()
        && certificate.valid_on(common::today())
        && signing::verify_role(certificate, CertificateRole::Node);
    if !member {
        return Err(Box::new(StatusCode::FORBIDDEN.into_response()));
    }
    if request
        .address
        .as_deref()
        .is_some_and(|a| normalize_address(a).is_none())
    {
        return Err(Box::new(StatusCode::BAD_REQUEST.into_response()));
    }
    let list = root_list(engine).map_err(|err| {
        tracing::error!("{err}");
        Box::new(StatusCode::INTERNAL_SERVER_ERROR.into_response())
    })?;
    // Its own status and a body signed for this request, so the member tells revocation from
    // other refusals and from a 410 forged on the path.
    if list.revoked.iter().any(|r| r.key == certificate.tagger_key) {
        let now = crate::peers::unix_now();
        engine
            .revocations
            .lock()
            .unwrap()
            .note_revoked_poll(&certificate.tagger_key, now);
        let answer = signing::sign_revoked(
            &engine.key,
            &certificate.tagger_key,
            &request.stamp.nonce,
            now,
        );
        return Err(Box::new((StatusCode::GONE, Json(answer)).into_response()));
    }
    Ok((request, list))
}
