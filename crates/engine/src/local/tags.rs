//! `POST /tags` and `GET /tags/pending`: a caller's tags and their queue.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use common::{Certificate, LocalOverride, Tag, TagDirection, page_id, signing};

use super::bad_request;
use super::store::{MAX_ID_BYTES, MAX_TAGS, Queue, Queued, changed, queue_of, trim_queued_tags};
use super::subscribed::maintainer;
use crate::peers::unix_now;
use crate::state::Engine;
use crate::{user_filters, users};

/// Longest hold a tag may ask for; the browser's is 15 s (D0079).
const MAX_HOLD_SECS: u64 = 300;

/// A status and its plain-text reason.
pub(super) type Refusal = (StatusCode, &'static str);

pub(super) const NOT_ACTIVE: Refusal = (
    StatusCode::FORBIDDEN,
    "not the active certificate of this user of this node",
);

#[derive(Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Belongs,
    DoesNotBelong,
    Untag,
}

/// Whose queue a tag route works on, as the web names it: a user the web logged in, or a
/// browser by its visitor id (D0079). The user API is the internal hop between the web and the
/// engine (D0070), so the web's word is taken.
#[derive(Deserialize, Default)]
pub struct Caller {
    user: Option<String>,
    visitor: Option<String>,
}

impl Caller {
    /// The queue's key in [`Local::queues`](super::Local::queues) and the user's name, or the
    /// refusal.
    pub(super) fn key(&self, engine: &Engine) -> Result<(String, Option<String>), Refusal> {
        match (&self.user, &self.visitor) {
            (Some(name), None) => match users::exists(engine, name) {
                Ok(true) => Ok((format!("user:{name}"), Some(name.clone()))),
                Ok(false) => Err((StatusCode::BAD_REQUEST, "user: not a user of this node")),
                Err(err) => Err(failed(err)),
            },
            (None, Some(id))
                if (16..=64).contains(&id.len())
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
            {
                Ok((format!("visitor:{id}"), None))
            }
            _ => Err((
                StatusCode::BAD_REQUEST,
                "expected user, or visitor as 16 to 64 base64url characters",
            )),
        }
    }
}

#[derive(Deserialize)]
pub struct TagRequest {
    url: String,
    filter: String,
    action: Action,
    #[serde(flatten)]
    caller: Caller,
    /// With `certificate` and `signature`: the tag as the browser signed it, `id` being the
    /// URL's canonical page id (D0079, option c).
    day: Option<u32>,
    certificate: Option<Certificate>,
    signature: Option<String>,
    /// Seconds until the engine sends the tag itself (D0079); 0 sends it at once.
    hold_secs: Option<u64>,
}

/// `POST /tags`' answer.
#[derive(Debug, Serialize, Deserialize)]
pub struct Tagged {
    /// Unix second the engine sends the tag; absent while it waits for a submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_at: Option<u64>,
    /// The caller has consented to the filter's maintainer; a held tag without it waits for the
    /// consent and a submission.
    pub consented: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Pending {
    pub maintainer: String,
    pub consented: bool,
    /// The caller's tags as a submission sends them: unsigned ones dated today (the browser may
    /// sign them, else they go anonymous), signed ones as signed, held ones with `send_at`.
    pub tags: Vec<Queued>,
}

/// `POST /tags`: a local override at once, and the tag queued in the caller's queue, held for
/// `hold_secs` if asked; `untag` drops both, also within the hold. A new tag on the same page
/// and filter replaces the caller's earlier one (D0007). A tag that would grow the queue past
/// 100 is 409.
pub async fn tag(State(engine): State<Arc<Engine>>, Json(request): Json<TagRequest>) -> Response {
    let Ok(id) = page_id(&request.url) else {
        return bad_request("not a page URL");
    };
    if id.len() > MAX_ID_BYTES {
        return bad_request("page id: at most 2048 bytes");
    }
    let filter = request.filter;
    let (key, user) = match request.caller.key(&engine) {
        Ok(key) => key,
        Err(refusal) => return refusal.into_response(),
    };
    let subscriptions = user_filters::subscriptions_for(&engine, user.as_deref());
    let Some(subscription) = subscriptions.iter().find(|s| s.filter == filter) else {
        return bad_request("not a subscribed filter");
    };
    let direction = match request.action {
        Action::Belongs => Some(TagDirection::Belongs),
        Action::DoesNotBelong => Some(TagDirection::DoesNotBelong),
        Action::Untag => None,
    };
    let signed = match (request.certificate, request.signature, direction) {
        (None, None, _) => None,
        (Some(certificate), Some(signature), Some(direction)) => {
            // Signed as it goes to the host: under the host's name for the filter.
            let host_filter = engine
                .host_filter(&filter)
                .unwrap_or_else(|| filter.clone());
            let tag = Tag {
                id: id.clone(),
                filter: host_filter,
                direction,
                day: request.day.unwrap_or_default(),
                certificate: None,
                signature: Some(signature),
            };
            if let Err(refusal) = check_signed(&engine, &tag, &certificate, user.as_deref()) {
                return refusal.into_response();
            }
            // Queued under the local name, like every tag of this node.
            Some(Tag {
                filter: filter.clone(),
                certificate: Some(certificate),
                ..tag
            })
        }
        _ => return bad_request("a signed tag needs certificate and signature, and no undo"),
    };
    let send_at = match request.hold_secs {
        None => None,
        Some(secs) if secs <= MAX_HOLD_SECS => Some(unix_now() + secs),
        Some(_) => return bad_request("hold_secs: at most 300"),
    };
    let maintainer = maintainer(subscription);

    let config = &engine.config;
    let (send_at, consented) = {
        let mut local = engine.local.lock().unwrap();
        let overridden = local
            .overrides
            .iter()
            .any(|o| o.filter == filter && o.id == id);
        // At the cap the oldest override a visitor made goes, so visitors cannot fill the node
        // for everyone; users' overrides stay, and with only those left a new tag is refused.
        let mut victim = None;
        if direction.is_some() && !overridden && local.overrides.len() >= config.max_overrides {
            let visitors = &local.visitor_overrides;
            let oldest = local
                .overrides
                .iter()
                .position(|o| visitors.contains(&(o.filter.clone(), o.id.clone())));
            let Some(oldest) = oldest else {
                let refusal = "this node holds as many tags as it takes";
                return (StatusCode::CONFLICT, refusal).into_response();
            };
            victim = Some(oldest);
        }
        let queue = queue_of(&mut local, &key, config.max_visitor_queues);
        let replaces = queue.tags.iter().any(|queued| queued.is(&filter, &id));
        if direction.is_some() && !replaces && queue.tags.len() >= MAX_TAGS {
            let refusal = "100 tags wait already; submit them first";
            return (StatusCode::CONFLICT, refusal).into_response();
        }
        // A tag of this caller on the page and filter being sent now must not come back if that
        // send fails: this one replaces it.
        let in_flight = (key.clone(), filter.clone(), id.clone());
        if let Some(superseded) = engine.in_flight.lock().unwrap().get_mut(&in_flight) {
            *superseded = true;
        }
        queue.tags.retain(|queued| !queued.is(&filter, &id));
        let consented = queue.consented.contains(&maintainer);
        let send_at = send_at.filter(|_| consented && direction.is_some());
        if let Some(direction) = direction {
            let tag = signed.unwrap_or_else(|| Tag {
                id: id.clone(),
                filter: filter.clone(),
                direction,
                day: common::today(),
                certificate: None,
                signature: None,
            });
            queue.tags.push(Queued {
                tag,
                send_at,
                url: Some(subscription.url.clone()),
                key: Some(signing::encode_key(&subscription.key)),
            });
        }
        if queue.tags.is_empty() && queue.consented.is_empty() {
            local.queues.remove(&key);
        }
        if key.starts_with("visitor:") {
            trim_queued_tags(&mut local, &key, config.max_queued_tags);
        }
        if let Some(victim) = victim {
            let old = local.overrides.remove(victim);
            local.visitor_overrides.remove(&(old.filter, old.id));
        }
        local
            .overrides
            .retain(|o| !(o.filter == filter && o.id == id));
        let made = (filter.clone(), id.clone());
        if direction.is_some() && key.starts_with("visitor:") {
            local.visitor_overrides.insert(made);
        } else {
            local.visitor_overrides.remove(&made);
        }
        if let Some(direction) = direction {
            local.overrides.push(LocalOverride {
                filter,
                id,
                direction,
            });
        }
        (send_at, consented)
    };
    changed(&engine);
    Json(Tagged { send_at, consented }).into_response()
}

/// `GET /tags/pending?user=<name>` or `?visitor=<id>`: the caller's queued tags by maintainer,
/// maintainers with none left out.
pub async fn pending(State(engine): State<Arc<Engine>>, Query(caller): Query<Caller>) -> Response {
    let (key, user) = match caller.key(&engine) {
        Ok(key) => key,
        Err(refusal) => return refusal.into_response(),
    };
    let subscriptions = user_filters::subscriptions_for(&engine, user.as_deref());
    let local = engine.local.lock().unwrap();
    let today = common::today();
    let empty = Queue::default();
    let queue = local.queues.get(&key).unwrap_or(&empty);
    let mut pending: Vec<Pending> = Vec::new();
    for subscription in &subscriptions {
        let maintainer = maintainer(subscription);
        let of_filter = |queued: &&Queued| queued.tag.filter == subscription.filter;
        let tags = queue.tags.iter().filter(of_filter).map(|queued| {
            let mut queued = queued.clone();
            if queued.tag.signature.is_none() {
                queued.tag.day = today;
            }
            // Where it goes is the engine's business; the page shows the filter by name.
            queued.url = None;
            queued.key = None;
            queued
        });
        match pending.iter_mut().find(|p| p.maintainer == maintainer) {
            Some(entry) => entry.tags.extend(tags),
            None => pending.push(Pending {
                consented: queue.consented.contains(&maintainer),
                maintainer,
                tags: tags.collect(),
            }),
        }
    }
    pending.retain(|p| !p.tags.is_empty());
    Json(pending).into_response()
}

/// Refuses a browser-signed `tag` (without its certificate attached) unless it is of today or
/// yesterday, signed by `certificate`'s tagger key, and `certificate` is the active one of a
/// user of this node: of `user` when the caller is a user.
fn check_signed(
    engine: &Engine,
    tag: &Tag,
    certificate: &Certificate,
    user: Option<&str>,
) -> Result<(), Refusal> {
    let today = common::today();
    let bad = |reason| Err((StatusCode::BAD_REQUEST, reason));
    if !(today.saturating_sub(1)..=today).contains(&tag.day) {
        return bad("a signed tag is not of today or yesterday");
    }
    let Some(signature) = &tag.signature else {
        return bad("a signed tag has no signature");
    };
    if !signing::verify(&certificate.tagger_key, &tag.signed_bytes(), signature) {
        return bad("a tag signature does not verify");
    }
    match users::active_user(engine, certificate) {
        Ok(Some(owner)) if user.is_none_or(|user| user == owner) => Ok(()),
        Ok(_) => Err(NOT_ACTIVE),
        Err(err) => Err(failed(err)),
    }
}

pub(super) fn failed(err: String) -> Refusal {
    tracing::error!("{err}");
    (StatusCode::INTERNAL_SERVER_ERROR, "the engine failed")
}
