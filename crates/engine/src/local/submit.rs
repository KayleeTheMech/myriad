//! Sending queued tags to their maintainers: `POST /tags/submit` and the held tags' timer.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use common::subscription::Subscription;
use common::{Certificate, Conflict, Tag, TagConflict, signing};

use super::bad_request;
use super::store::{LEGACY, MAX_TAGS, Queued, changed, on_the_wire, queue_of, routes};
use super::subscribed::maintainer;
use super::tags::{Caller, NOT_ACTIVE, failed};
use crate::peers::unix_now;
use crate::state::Engine;
use crate::{community, keys, user_filters, users};

/// Bounds each request to a filter maintainer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How often due held tags are looked for.
const HOLD_TICK: Duration = Duration::from_secs(1);
/// A held tag the maintainer did not take (unreachable, 429, 5xx) is tried again this much later.
const RETRY_SECS: u64 = 60;

#[derive(Deserialize)]
pub struct SubmitRequest {
    maintainer: String,
    #[serde(flatten)]
    caller: Caller,
    /// The browser's certificate from this node as issuer (D0076); without it every unsigned
    /// queued tag goes out anonymous.
    certificate: Option<Certificate>,
    /// Queued tags as the browser signed them: `id`, `filter`, `direction`, `day`, `signature`.
    signed: Option<Vec<Tag>>,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Submitted {
    pub accepted: usize,
    pub rejected: usize,
}

/// A tag taken from the queue `key` to be sent: as queued, and as it goes to the maintainer.
pub(super) type Sending = (String, Queued, Tag);

/// `POST /tags/submit`: records the caller's consent for the maintainer and sends the caller's
/// queued tags for it, held ones included. Tags signed when queued go as signed. Of the unsigned
/// ones, with a certificate only those the browser signed now go, with the certificate
/// attached, and the rest stay queued; without one they go anonymous, dated the day they are
/// sent, since the filters service accepts only today and yesterday. At most [`MAX_TAGS`] go per
/// request: more signed tags are 413, others beyond stay queued. Accepted and rejected tags leave the queue; on a transport
/// error, a 429 or a 5xx the rest goes back.
pub async fn submit(State(engine): State<Arc<Engine>>, body: Bytes) -> Response {
    let Ok(request) = serde_json::from_slice::<SubmitRequest>(&body) else {
        return bad_request("expected maintainer, and certificate with signed tags");
    };
    if request.signed.as_ref().is_some_and(|s| s.len() > MAX_TAGS) {
        let refusal = "at most 100 tags per submission";
        return (StatusCode::PAYLOAD_TOO_LARGE, refusal).into_response();
    }
    let (key, user) = match request.caller.key(&engine) {
        Ok(key) => key,
        Err(refusal) => return refusal.into_response(),
    };
    let subscriptions = user_filters::subscriptions_for(&engine, user.as_deref());
    let of_maintainer: Vec<&Subscription> = subscriptions
        .iter()
        .filter(|s| maintainer(s) == request.maintainer)
        .collect();
    let Some(first) = of_maintainer.first() else {
        return (StatusCode::NOT_FOUND, "unknown maintainer").into_response();
    };
    let tags_url = first.tags_url();
    let signed = request.signed.unwrap_or_default();
    match &request.certificate {
        Some(certificate) => match users::active_user(&engine, certificate) {
            Ok(Some(owner)) if user.as_ref().is_none_or(|user| *user == owner) => {}
            Ok(_) => return NOT_ACTIVE.into_response(),
            Err(err) => return failed(err).into_response(),
        },
        None if !signed.is_empty() => return bad_request("signed tags need their certificate"),
        None => {}
    }
    let routes = routes(&engine);
    // A tag belongs to the maintainer it was queued for, not to whichever filter holds its
    // local name now.
    let queued_for = |queued: &&Queued| {
        queued
            .route(&routes)
            .is_some_and(|(origin, _)| origin == request.maintainer)
    };
    let today = common::today();
    let host_filter = |queued: &Queued| {
        queued
            .route(&routes)
            .map_or_else(|| queued.tag.filter.clone(), |(_, host)| host)
    };
    let sending = {
        let mut local = engine.local.lock().unwrap();
        let queue = queue_of(&mut local, &key, engine.config.max_visitor_queues);
        let mine: Vec<&Queued> = queue.tags.iter().filter(queued_for).collect();
        let (presigned, unsigned): (Vec<&Queued>, Vec<&Queued>) =
            mine.into_iter().partition(|q| q.tag.signature.is_some());
        let mut sending: Vec<Sending> = presigned
            .into_iter()
            .map(|q| (key.clone(), q.clone(), q.tag.clone()))
            .collect();
        let now_signed = match &request.certificate {
            Some(certificate) => match verify_signed(signed, &unsigned, certificate, host_filter) {
                Ok(pairs) => pairs,
                Err(refusal) => return bad_request(refusal),
            },
            None => unsigned.into_iter().map(|q| anonymous(q, today)).collect(),
        };
        sending.extend(now_signed.into_iter().map(|(q, tag)| (key.clone(), q, tag)));
        sending.truncate(MAX_TAGS);
        queue
            .tags
            .retain(|q| !sending.iter().any(|(_, s, _)| s == q));
        queue.consented.insert(request.maintainer.clone());
        take(&engine, &sending);
        let sending: Vec<Sending> = sending
            .into_iter()
            .map(|(key, q, tag)| {
                let tag = on_the_wire(&q, tag, &routes);
                (key, q, tag)
            })
            .collect();
        sending
    };
    changed(&engine);
    Json(send_and_restore(&engine, &tags_url, sending).await).into_response()
}

/// Sends held tags whose hold has ended, every [`HOLD_TICK`]; runs for the engine's lifetime.
pub async fn run_holds(engine: Arc<Engine>) {
    loop {
        tokio::time::sleep(HOLD_TICK).await;
        send_due(&engine).await;
    }
}

/// One round of [`run_holds`]: takes every due held tag out of its queue and sends it to its
/// maintainer, by the caller's consent recorded when it was queued.
pub async fn send_due(engine: &Arc<Engine>) {
    let (now, today) = (unix_now(), common::today());
    let mut jobs: BTreeMap<String, Vec<Sending>> = BTreeMap::new();
    // The node's and all users' filters: only their user can have queued a tag on one.
    let routes = routes(engine);
    let mut dropped = false;
    {
        let mut local = engine.local.lock().unwrap();
        for (key, queue) in local.queues.iter_mut() {
            let due = |q: &Queued| q.send_at.is_some_and(|at| at <= now);
            let mut kept = Vec::new();
            for queued in std::mem::take(&mut queue.tags) {
                // A legacy tag of a filter that is gone has nowhere to go and nothing to wait for.
                if key == LEGACY && queued.route(&routes).is_none() {
                    dropped = true;
                    continue;
                }
                // Sent where it was queued for.
                match queued.route(&routes).filter(|_| due(&queued)) {
                    Some((origin, _)) => {
                        let (queued, tag) = if queued.tag.signature.is_some() {
                            (queued.clone(), queued.tag)
                        } else {
                            anonymous(&queued, today)
                        };
                        let tag = on_the_wire(&queued, tag, &routes);
                        let job = jobs.entry(format!("{origin}/tags")).or_default();
                        job.push((key.clone(), queued, tag));
                    }
                    None => kept.push(queued),
                }
            }
            queue.tags = kept;
        }
        // Taken tags are not in the queue, so a legacy queue without tags left is done.
        if local.queues.get(LEGACY).is_some_and(|q| q.tags.is_empty()) {
            local.queues.remove(LEGACY);
            dropped = true;
        }
        if jobs.is_empty() {
            if dropped {
                changed(engine);
            }
            return;
        }
        for sending in jobs.values() {
            take(engine, sending);
        }
    }
    changed(engine);
    for (tags_url, sending) in jobs {
        send_and_restore(engine, &tags_url, sending).await;
    }
}

/// Pairs each browser-signed tag with the unsigned queued tag it signs, as it goes to the
/// maintainer: unchanged, with `certificate` attached. One entry that matches no queued tag or
/// one already matched, is not of today or yesterday, or is not signed by the certificate's
/// tagger key refuses the whole submission. Entries name the filter by its local name, as the
/// queue does; the signature covers the host's name (`host_filter`).
fn verify_signed(
    signed: Vec<Tag>,
    queued: &[&Queued],
    certificate: &Certificate,
    host_filter: impl Fn(&Queued) -> String,
) -> Result<Vec<(Queued, Tag)>, &'static str> {
    let today = common::today();
    let mut sending: Vec<(Queued, Tag)> = Vec::new();
    for mut tag in signed {
        let Some(queued_tag) = queued.iter().find(|q| {
            (&q.tag.id, &q.tag.filter, q.tag.direction) == (&tag.id, &tag.filter, tag.direction)
        }) else {
            return Err("a signed tag is not queued");
        };
        if sending.iter().any(|(earlier, _)| earlier == *queued_tag) {
            return Err("a queued tag is signed twice");
        }
        if !(today.saturating_sub(1)..=today).contains(&tag.day) {
            return Err("a signed tag is not of today or yesterday");
        }
        if tag.certificate.is_some() {
            return Err("the certificate goes once, beside the signed tags");
        }
        let Some(signature) = &tag.signature else {
            return Err("a signed tag has no signature");
        };
        let as_sent = Tag {
            filter: host_filter(queued_tag),
            ..tag.clone()
        };
        if !signing::verify(&certificate.tagger_key, &as_sent.signed_bytes(), signature) {
            return Err("a tag signature does not verify");
        }
        tag.certificate = Some(certificate.clone());
        sending.push(((*queued_tag).clone(), tag));
    }
    Ok(sending)
}

/// An unsigned queued tag as it goes anonymous: dated `today`.
fn anonymous(queued: &Queued, today: u32) -> (Queued, Tag) {
    let tag = Tag {
        day: today,
        ..queued.tag.clone()
    };
    (queued.clone(), tag)
}

/// Marks tags taken from their queues as in flight; call under the state's lock.
pub(super) fn take(engine: &Engine, sending: &[Sending]) {
    let mut in_flight = engine.in_flight.lock().unwrap();
    for (key, queued, _) in sending {
        let id = (
            key.clone(),
            queued.tag.filter.clone(),
            queued.tag.id.clone(),
        );
        in_flight.insert(id, false);
    }
}

/// Sends taken tags, puts back those the maintainer did not take unless the caller has tagged
/// the same page and filter since, and ends their in-flight marks.
async fn send_and_restore(
    engine: &Arc<Engine>,
    tags_url: &str,
    sending: Vec<Sending>,
) -> Submitted {
    let ids: Vec<(String, String, String)> = sending
        .iter()
        .map(|(key, queued, _)| {
            (
                key.clone(),
                queued.tag.filter.clone(),
                queued.tag.id.clone(),
            )
        })
        .collect();
    let (submitted, unsent) = send(engine, tags_url, sending).await;
    restore(engine, unsent);
    let mut in_flight = engine.in_flight.lock().unwrap();
    for id in ids {
        in_flight.remove(&id);
    }
    submitted
}

/// Whether a 409 says the tag is stale. No readable body (an older filters service) counts as
/// not stale: the tag is kept.
async fn is_stale(response: reqwest::Response) -> bool {
    let body = common::limits::read_bounded(response, 1024).await;
    let conflict = body
        .ok()
        .and_then(|b| serde_json::from_slice::<TagConflict>(&b).ok());
    conflict.is_some_and(|c| c.error == Conflict::Stale)
}

/// Sends the tags in order; stops at a transport error, a 429 or a 5xx. Tags signed by a
/// certificate that is no longer a user's active one are dropped as rejected. A 409 keeps its
/// tag and goes on with the next, unless it says "stale": then the tag is dropped as rejected. Returns the counts and the tags not sent.
async fn send(
    engine: &Engine,
    tags_url: &str,
    sending: Vec<Sending>,
) -> (Submitted, Vec<(String, Queued)>) {
    let mut submitted = Submitted::default();
    let mut active: Vec<(Certificate, bool)> = Vec::new();
    // Tags a block filter's former holder refused with 409; tried again, by then at the holder
    // followed (`filters::apply_delegations`).
    let mut conflicts: Vec<(String, Queued)> = Vec::new();
    let rest = |from: usize, conflicts: Vec<(String, Queued)>| -> Vec<(String, Queued)> {
        let rest = sending[from..].iter();
        let rest = rest.map(|(key, queued, _)| (key.clone(), queued.clone()));
        conflicts.into_iter().chain(rest).collect()
    };
    // A member node's own certificate travels with its users' certificates, so the maintainer
    // can follow the chain to the root (D0073, plan choice A).
    let chain = community::own_certificate(engine).map(Box::new);
    for (i, (_, _, tag)) in sending.iter().enumerate() {
        // Already under the host's name for the filter (`on_the_wire`).
        let mut tag = tag.clone();
        if let Some(certificate) = &mut tag.certificate {
            let known = active
                .iter()
                .find(|(c, _)| c == certificate)
                .map(|(_, a)| *a);
            let is_active = known.unwrap_or_else(|| {
                let is_active = matches!(users::active_user(engine, certificate), Ok(Some(_)));
                active.push((certificate.clone(), is_active));
                is_active
            });
            if !is_active {
                submitted.rejected += 1;
                continue;
            }
            certificate.issuer_certificate = chain.clone();
        }
        // Forwarded under this node's key: a filters service takes tags from engines only, after
        // this node's user rules have applied.
        let body = serde_json::to_vec(&tag).expect("a tag serializes");
        let mut request = engine
            .http
            .post(tags_url)
            .timeout(REQUEST_TIMEOUT)
            .header("content-type", "application/json")
            .body(body.clone());
        for (name, value) in keys::sign(&engine.key, &body) {
            request = request.header(name, value);
        }
        let sent = request.send().await;
        let (status, stale) = match sent {
            Ok(response) if response.status() == StatusCode::CONFLICT => {
                (StatusCode::CONFLICT, is_stale(response).await)
            }
            Ok(response) => (response.status(), false),
            Err(err) => {
                common::outage_failed!(
                    tags_url,
                    format!("tag submission to {tags_url}"),
                    err.without_url()
                );
                return (submitted, rest(i, conflicts));
            }
        };
        if status.is_success() {
            common::outage_recovered!(tags_url, format!("tag submission to {tags_url}"));
            submitted.accepted += 1;
        } else if status == StatusCode::CONFLICT && stale {
            // A vote older than the tagger's pending one is never acceptable.
            submitted.rejected += 1;
        } else if status == StatusCode::CONFLICT {
            // A filters service that is no holder of the block filter (any more) answers 409: the
            // vote is kept, not lost with the old order.
            let (key, queued, _) = &sending[i];
            conflicts.push((key.clone(), queued.clone()));
        } else if status.is_client_error()
            && status != StatusCode::TOO_MANY_REQUESTS
            && status != StatusCode::UPGRADE_REQUIRED
        {
            submitted.rejected += 1;
        } else {
            common::outage_failed!(
                tags_url,
                format!("tag submission to {tags_url}"),
                format!("answered {status}")
            );
            return (submitted, rest(i, conflicts));
        }
    }
    // Only counts: a log line never names the id, filter or tagger (D0007).
    tracing::info!(
        accepted = submitted.accepted,
        rejected = submitted.rejected,
        kept = conflicts.len(),
        "tags submitted"
    );
    (submitted, conflicts)
}

/// Puts tags not sent back at the front of their queues, unless a newer tag on the same page
/// and filter replaced them meanwhile; held ones are tried again [`RETRY_SECS`] later.
pub(super) fn restore(engine: &Engine, unsent: Vec<(String, Queued)>) {
    if unsent.is_empty() {
        return;
    }
    let retry_at = unix_now() + RETRY_SECS;
    {
        let mut local = engine.local.lock().unwrap();
        let in_flight = engine.in_flight.lock().unwrap();
        for (key, mut queued) in unsent.into_iter().rev() {
            let id = (
                key.clone(),
                queued.tag.filter.clone(),
                queued.tag.id.clone(),
            );
            // Tagged again since it was taken (also a counter-vote that went meanwhile).
            if in_flight.get(&id).copied().unwrap_or(false) {
                continue;
            }
            let queue = local.queues.entry(key).or_default();
            if queue
                .tags
                .iter()
                .any(|q| q.is(&queued.tag.filter, &queued.tag.id))
            {
                continue;
            }
            if queued.send_at.is_some() {
                queued.send_at = Some(retry_at);
            }
            queue.tags.insert(0, queued);
        }
    }
    changed(engine);
}
