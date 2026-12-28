//! `POST /tags` (D0007, D0054). A submission is logged as "tag accepted" or
//! "tag rejected", never with its id, filter or tagger; the address is used only for the rate
//! limit, in memory.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use ed25519_dalek::VerifyingKey;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use common::limits::{address_key, client_address};
use common::{Certificate, Conflict, MAX_ID_BYTES, Tag, TagConflict, Tier, signing};

use crate::rules;
use crate::state::Filters;
use crate::store::{FilterState, Pending, TaggerRef};

/// Largest `POST /tags` body; larger ones get 413. A valid tag with an attached node certificate
/// (D0073) is under 5 KiB as serde_json writes it (an id of `"` or `\`, two bytes each) and about
/// 16.2 KiB with every string character written as `\uXXXX`.
pub const MAX_TAG_BYTES: usize = 20 * 1024;

/// What a signed tag says about its signer.
struct Signer {
    tagger_ref: TaggerRef,
    issuer: String,
    /// Whether the vote counts; else it is a report.
    counts: bool,
    /// The root the vote counts through, when its issuer is not accepted itself.
    root: Option<String>,
}

pub async fn submit(
    State(filters): State<Arc<Filters>>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let client = client_address(remote.ip(), &headers, &filters.config.trusted_proxies);
    // Not logged: a flood would otherwise fill the log.
    if filters.per_ip.check_key(&address_key(client)).is_err() {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let forwarder = match admit(&headers, &body) {
        Ok(forwarder) => forwarder,
        Err(status) => return status.into_response(),
    };
    match accept(&filters, &signing::encode_key(&forwarder), &body) {
        Ok(()) => {
            tracing::info!("tag accepted");
            StatusCode::ACCEPTED.into_response()
        }
        Err(refusal) => {
            tracing::info!("tag rejected");
            refusal.into_response()
        }
    }
}

/// Admission after the per-IP limit and the body limit, cheapest check first: the protocol
/// header (426), a well-formed key and signature header (401; [`claimed_signature`] takes no
/// body, so it cannot verify), and only then the one signature check. Only an engine forwards:
/// its node key signs the body, so its user rules (consent, limits, hold time, revocation) have
/// applied. A key is not looked up before the check: a node whose chain to the root is first
/// shown by a signed tag is trusted only afterwards (`known_forwarder`). Another protocol major,
/// or none: the tag's fields may mean something else (docs/protocol.md 4.4); the engine keeps
/// the tag queued.
fn admit(headers: &HeaderMap, body: &[u8]) -> Result<VerifyingKey, StatusCode> {
    if !signing::same_protocol(headers) {
        tracing::warn!(
            "tag refused: the sender's Myriad-Protocol is not {}",
            signing::PROTOCOL
        );
        return Err(StatusCode::UPGRADE_REQUIRED);
    }
    let signed = claimed_signature(headers)
        .filter(|(key, signature)| signing::verify_with(key, body, signature));
    match signed {
        Some((key, _)) => Ok(key),
        None => {
            tracing::info!("tag rejected");
            Err(StatusCode::UNAUTHORIZED)
        }
    }
}

/// The key and signature the headers claim, when both are present and well formed; nothing is
/// verified.
fn claimed_signature(headers: &HeaderMap) -> Option<(VerifyingKey, &str)> {
    let key = signing::decode_key(headers.get(signing::KEY_HEADER)?.to_str().ok()?)?;
    let signature = headers.get(signing::SIGNATURE_HEADER)?.to_str().ok()?;
    Some((key, signature))
}

/// Why a tag was refused: a bare status, or a 409 that says which of its two causes it is.
enum Refusal {
    Status(StatusCode),
    Conflict(Conflict),
}

impl From<StatusCode> for Refusal {
    fn from(status: StatusCode) -> Self {
        Refusal::Status(status)
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        match self {
            Refusal::Status(status) => status.into_response(),
            Refusal::Conflict(error) => {
                (StatusCode::CONFLICT, Json(TagConflict { error })).into_response()
            }
        }
    }
}

pub fn tagger_ref(secret: &[u8; 32], tagger_key: &[u8; 32]) -> TaggerRef {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("HMAC takes any key length");
    mac.update(tagger_key);
    mac.finalize().into_bytes().into()
}

pub fn valid_id(id: &str) -> bool {
    let rest = id
        .strip_prefix("page:")
        .or_else(|| id.strip_prefix("domain:"));
    rest.is_some_and(|rest| !rest.is_empty())
        && id.len() <= MAX_ID_BYTES
        && !id.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// Stores the tag, forwarded by the node `forwarder` (wire form), as a counted vote or a report.
/// A forwarder this service does not trust, or the wrong one for the tag's certificate, gets 403;
/// so do banned taggers; a resubmission older than the tagger's pending vote gets 409.
fn accept(filters: &Filters, forwarder: &str, body: &[u8]) -> Result<(), Refusal> {
    if !only_tag_fields(body) {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    let tag: Tag = serde_json::from_slice(body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let today = filters.today();
    let secret = filters
        .secrets
        .read()
        .unwrap()
        .get(&tag.filter)
        .copied()
        .ok_or(StatusCode::BAD_REQUEST)?;
    check_target(filters, &tag, today)?;
    let signer = verify_signer(filters, forwarder, &tag, &secret, today)?;
    record_vote(filters, tag, signer, today)
}

/// Whether `tag` names an id and a filter that take tags today.
fn check_target(filters: &Filters, tag: &Tag, today: u32) -> Result<(), Refusal> {
    // Yesterday to tomorrow: older tags are refused, so a replay has a two-day reach.
    if !valid_id(&tag.id) || tag.day > today + 1 || tag.day + 1 < today {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    // A retired filter takes no tags (D0058).
    let (block, retired) = filters
        .state
        .lock()
        .unwrap()
        .iter()
        .find(|filter| filter.name == tag.filter)
        .map(|filter| (filter.tier == Tier::Block, filter.listing.retired))
        .ok_or(StatusCode::BAD_REQUEST)?;
    if retired {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    // Handed over to other holders: its tags go there (D0061). Every holder in the order
    // takes them, so a later one has the votes when it starts releasing (D0061).
    let delegated = || {
        let revoked = filters.revoked.read().unwrap();
        revoked
            .delegation(&tag.filter)
            .is_some_and(|delegation| delegation.rank(&filters.public_key).is_none())
    };
    if block && delegated() {
        return Err(Refusal::Conflict(Conflict::Delegated));
    }
    // Block filters take domains only from culls, and `useful` holds pages.
    if tag.id.starts_with("domain:") && (block || tag.filter == rules::USEFUL) {
        return Err(StatusCode::BAD_REQUEST.into());
    }
    Ok(())
}

/// Who signed `tag`, and whether the vote may count; `None` for an unsigned tag, which is a
/// report. Checked before the state's lock is taken. The forwarder is the node that issued the
/// tag's certificate (a user's tag comes from the user's own node), and is trusted when
/// [`trust`] accepts it as the issuer; an unsigned tag needs a forwarder known already.
fn verify_signer(
    filters: &Filters,
    forwarder: &str,
    tag: &Tag,
    secret: &[u8; 32],
    today: u32,
) -> Result<Option<Signer>, StatusCode> {
    let certificate = match (&tag.certificate, &tag.signature) {
        (None, None) => return known_forwarder(filters, forwarder).map(|()| None),
        (Some(certificate), Some(_)) => certificate,
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    // A tagger certificate only (a node's fails here, D0072), valid today.
    if !signing::verify_tag(tag) || !certificate.valid_on(today) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let tagger = signing::decode_key(&certificate.tagger_key).ok_or(StatusCode::BAD_REQUEST)?;
    let issuer = signing::decode_key(&certificate.issuer_key)
        .map(|key| signing::encode_key(&key))
        .ok_or(StatusCode::BAD_REQUEST)?;
    if issuer != forwarder {
        return Err(StatusCode::FORBIDDEN);
    }
    let root = trust(filters, certificate, &issuer, today)?;
    let counts =
        certificate.day <= today && today - certificate.day >= filters.config.probation_days;
    Ok(Some(Signer {
        tagger_ref: tagger_ref(secret, tagger.as_bytes()),
        issuer,
        counts,
        root,
    }))
}

/// Whether `forwarder` may send an unsigned tag: a node this service accepts as an issuer, or
/// one whose certificate chain to the root a signed tag showed since the start. Not a revoked
/// node.
fn known_forwarder(filters: &Filters, forwarder: &str) -> Result<(), StatusCode> {
    let known = filters.config.accepted_issuers.contains(forwarder)
        || filters.chain_nodes.lock().unwrap().contains(forwarder);
    if known && !filters.revoked.read().unwrap().node(forwarder) {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

/// The root a verified tagger certificate's vote counts through when its issuer is not accepted
/// itself (D0073); `None` when the issuer is accepted. 400 for a tagger key that is a node key
/// known here (D0072); 403 for a revoked tagger or issuer key, like a ban, and for an
/// issuer that is neither accepted nor certified by the root: only nodes this service trusts
/// forward tags.
fn trust(
    filters: &Filters,
    certificate: &Certificate,
    issuer: &str,
    today: u32,
) -> Result<Option<String>, StatusCode> {
    let tagger = certificate.tagger_key.as_str();
    let root = filters.config.root.as_ref().map(|root| root.key.as_str());
    let revoked = filters.revoked.read().unwrap();
    let node_key = tagger == issuer
        || root == Some(tagger)
        || filters.config.accepted_issuers.contains(tagger)
        || revoked.node(tagger)
        || filters.chain_nodes.lock().unwrap().contains(tagger);
    if node_key {
        return Err(StatusCode::BAD_REQUEST);
    }
    if revoked.tagger(tagger) || revoked.node(issuer) {
        return Err(StatusCode::FORBIDDEN);
    }
    if filters.config.accepted_issuers.contains(issuer) {
        return Ok(None);
    }
    match root {
        Some(root) if signing::chain_reaches(certificate, root, today) => {
            filters
                .chain_nodes
                .lock()
                .unwrap()
                .insert(issuer.to_owned());
            Ok(Some(root.to_owned()))
        }
        _ => Err(StatusCode::FORBIDDEN),
    }
}

/// Stores `tag` in its filter as a counted vote of `signer`, or as a report.
fn record_vote(
    filters: &Filters,
    tag: Tag,
    signer: Option<Signer>,
    today: u32,
) -> Result<(), Refusal> {
    let mut state = filters.state.lock().unwrap();
    let filter = state
        .iter_mut()
        .find(|filter| filter.name == tag.filter)
        .expect("every filter has a secret and a state");
    let Some(Signer {
        tagger_ref,
        issuer,
        counts,
        root,
    }) = signer
    else {
        return reported(filter, &tag.id);
    };
    if filter.banned.contains(&tagger_ref) {
        return Err(StatusCode::FORBIDDEN.into());
    }
    if !counts {
        return reported(filter, &tag.id);
    }
    let vote = Pending {
        direction: tag.direction,
        day: tag.day,
        issuer,
        root,
    };
    // A resubmission replaces the tagger's vote and uses no more of the domain cap; an older
    // one is a replay or arrived late.
    if let Some(earlier) = filter
        .pending
        .get_mut(&tag.id)
        .and_then(|tally| tally.get_mut(&tagger_ref))
    {
        if vote.day < earlier.day {
            return Err(Refusal::Conflict(Conflict::Stale));
        }
        *earlier = vote;
        filter.dirty = true;
        return Ok(());
    }
    // The cap counts by the tag's day, so replayed tags of yesterday cannot use up today's.
    if filter.cap_day != today {
        filter.caps.retain(|(_, _, day), _| day + 1 >= today);
        filter.cap_day = today;
    }
    let domain = common::domain_of(&tag.id).unwrap_or_else(|| tag.id.clone());
    let used = filter
        .caps
        .entry((tagger_ref, domain, tag.day))
        .or_default();
    if *used >= filters.config.domain_cap {
        return reported(filter, &tag.id);
    }
    *used += 1;
    filter
        .pending
        .entry(tag.id)
        .or_default()
        .insert(tagger_ref, vote);
    filter.dirty = true;
    Ok(())
}

/// Stores a report on `id`, or drops it when the filter holds as many reports as it keeps. Either
/// way 202: reports are advisory, and an engine stops submitting at any 5xx, so an error here
/// would hold back the counted votes queued behind the report.
fn reported(filter: &mut FilterState, id: &str) -> Result<(), Refusal> {
    filter.report(id);
    Ok(())
}

/// Whether `body` holds exactly D0007's fields and the certificate's (D0072), with at most one
/// attached issuer certificate: an extra one is a client sending more than the tag (D0007
/// consequences), refused rather than dropped.
fn only_tag_fields(body: &[u8]) -> bool {
    const TAG: &[&str] = &[
        "id",
        "filter",
        "direction",
        "day",
        "certificate",
        "signature",
    ];
    let Ok(serde_json::Value::Object(tag)) = serde_json::from_slice(body) else {
        return false;
    };
    let certificate_ok = match tag.get("certificate") {
        None => true,
        Some(certificate) => only_certificate_fields(certificate, true),
    };
    certificate_ok && tag.keys().all(|key| TAG.contains(&key.as_str()))
}

/// A certificate's fields; `chained` allows an attached issuer certificate, which itself may not
/// carry one (D0073 has one level below the root).
fn only_certificate_fields(certificate: &serde_json::Value, chained: bool) -> bool {
    const CERTIFICATE: &[&str] = &[
        "tagger_key",
        "issuer_key",
        "day",
        "role",
        "expires",
        "depth",
        "permissions",
        "address",
        "signature",
    ];
    const PERMISSIONS: &[&str] = &["certify_taggers", "certify_nodes"];
    let serde_json::Value::Object(fields) = certificate else {
        return false;
    };
    fields.iter().all(|(key, value)| match key.as_str() {
        "issuer_certificate" => chained && only_certificate_fields(value, false),
        "permissions" => value
            .as_object()
            .is_some_and(|fields| fields.keys().all(|key| PERMISSIONS.contains(&key.as_str()))),
        key => CERTIFICATE.contains(&key),
    })
}

#[cfg(test)]
mod tests;
