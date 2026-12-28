//! The routes under `/users/subscriptions`.

use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use common::releases::ReleaseError;
use common::subscription::{self, FetchError, Subscription, VerifiedRelease};
use common::{FilterInfo, Tier, signing};

use super::address;
use super::checks::{at_hosted_address, cap_refusal, host_refusal, refusal, trusted_origin};
use super::outside::{self, Outside};
use super::{FILE, UserFilter, UserFilters, add, of, same};
use crate::peers::unix_now;
use crate::state::Engine;
use crate::{datadir, local, metadata, users};

#[derive(Deserialize)]
pub struct UserQuery {
    user: String,
}

#[derive(Serialize)]
pub struct OwnFilter {
    /// The name to use on this node (tags, choice, badges).
    filter: String,
    url: String,
    key: String,
    /// Why the filter is neither fetched nor applied now; absent while it applies.
    #[serde(skip_serializing_if = "Option::is_none")]
    paused: Option<&'static str>,
    /// Subscribed from outside the trusted network (D0060); absent otherwise.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    outside: bool,
}

#[derive(Deserialize)]
pub struct SubscribeRequest {
    user: String,
    #[serde(flatten)]
    filter: UserFilter,
}

#[derive(Deserialize)]
pub struct RemoveRequest {
    user: String,
    url: String,
}

#[derive(Deserialize)]
pub struct PreviewQuery {
    url: String,
    key: String,
    /// Who would subscribe; without it only the host checks apply.
    user: Option<String>,
}

#[derive(Serialize)]
pub struct Preview {
    /// The host's metadata for the filter from its signed index, when it serves one.
    #[serde(skip_serializing_if = "Option::is_none")]
    filter: Option<FilterInfo>,
    host_key: String,
    /// The first 8 characters of the key, as local names carry it.
    fingerprint: String,
    subscribable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    /// For a logged-in user and a host outside the trusted network: their outside filters so
    /// far and the cap.
    #[serde(skip_serializing_if = "Option::is_none")]
    outside: Option<Outside>,
}

/// `GET /users/subscriptions?user=`: the user's own filters, with the names this node uses.
pub async fn subscriptions(
    State(engine): State<Arc<Engine>>,
    Query(query): Query<UserQuery>,
) -> Response {
    if let Some(refusal) = unknown_user(&engine, &query.user) {
        return refusal;
    }
    let own: Vec<OwnFilter> = of(&engine, &query.user)
        .into_iter()
        .map(|f| OwnFilter {
            filter: f.subscription.filter.clone(),
            url: f.subscription.url.clone(),
            key: signing::encode_key(&f.subscription.key),
            paused: f.paused,
            outside: f.outside,
        })
        .collect();
    Json(own).into_response()
}

/// `POST /users/subscriptions` `{user, url, key}`: checks the host and the caps, fetches
/// the filter's release (signed by `key`, naming the filter) and, if the host serves one, its
/// index (signed by `key`); stores the subscription with the user and holds the release. 400 for
/// a bad entry (a URL [`address::filter_url`] refuses), 403 with the reason when it cannot be
/// subscribed, 429 when the outside fetch budget is spent, 502 when the host does not answer
/// with a valid release within 10 s.
pub async fn subscribe(
    State(engine): State<Arc<Engine>>,
    Json(mut request): Json<SubscribeRequest>,
) -> Response {
    if let Some(refusal) = unknown_user(&engine, &request.user) {
        return refusal;
    }
    request.filter.url = match address::filter_url(&request.filter.url) {
        Ok(url) => at_hosted_address(&engine, &url),
        Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
    };
    let s = match request.filter.subscription() {
        Ok(s) => s,
        Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
    };
    if let Some(reason) = refusal(&engine, &request.user, &s) {
        return (StatusCode::FORBIDDEN, reason).into_response();
    }
    let outside = !trusted_origin(&engine, &s);
    if outside {
        if !outside::fetchable(&engine, &s) {
            return (StatusCode::FORBIDDEN, address::NOT_PUBLIC).into_response();
        }
        if let Some(reason) = outside::fetch_budget(&engine, &request.user) {
            return (StatusCode::TOO_MANY_REQUESTS, reason).into_response();
        }
        if !outside::public_host(&engine, &s).await {
            return (StatusCode::FORBIDDEN, address::NOT_PUBLIC).into_response();
        }
    }
    let http = match outside {
        true => engine.outside_http.clone(),
        false => user_client(),
    };
    let fetched = tokio::time::timeout(USER_FETCH_DEADLINE, async {
        // A label-tier release only (the subscription's tier): block is never a user's choice
        // (D0059), and its size cap is the label tier's.
        let release = subscription::fetch(&http, &s, None, unix_now(), engine.config.label_cap);
        // Every other failure reads the same, so the answer says nothing of what the address
        // served; a wrong tier is refused only after the signature checked out.
        let release = match release.await {
            Ok(Some(release)) => release,
            Err(FetchError::Release(ReleaseError::WrongTier)) => {
                return Err((StatusCode::FORBIDDEN, BLOCK_REFUSED));
            }
            _ => {
                let reason = "the host gave no release of this filter signed by this key";
                return Err((StatusCode::BAD_GATEWAY, reason));
            }
        };
        index_check(&http, &s).await.map(|()| release)
    });
    let release = match fetched.await {
        Ok(Ok(release)) => release,
        Ok(Err((status, reason))) => return (status, reason).into_response(),
        Err(_) => {
            let reason = "the host gave no release of this filter signed by this key";
            return (StatusCode::BAD_GATEWAY, reason).into_response();
        }
    };
    let entry = UserFilter {
        url: s.url.clone(),
        key: signing::encode_key(&s.key),
        outside,
    };
    let (worker, user, checked) = (Arc::clone(&engine), request.user.clone(), s.clone());
    let stored = datadir::blocking(move || {
        let mut refused = None;
        let dir = worker.config.data_dir.clone();
        let stored = datadir::update(&dir, FILE, |all: &mut UserFilters| {
            // Again under the lock: concurrent requests passed the first check together.
            refused = cap_refusal(&worker, all, &user, &checked);
            if refused.is_some() {
                return None;
            }
            all.entry(user).or_default().push(entry);
            Some(())
        });
        stored.map(|_| refused)
    })
    .await;
    match stored {
        Ok(Some(reason)) => return (StatusCode::FORBIDDEN, reason).into_response(),
        Ok(None) => {}
        Err(err) => return failed(err),
    }
    if !hold(&engine, s, release) {
        let reason = "no free name for this filter on this node";
        return (StatusCode::CONFLICT, reason).into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

/// `POST /users/subscriptions/remove` `{user, url}`: drops the user's subscription; the filter
/// stays held while another user subscribes to it.
pub async fn remove(
    State(engine): State<Arc<Engine>>,
    Json(request): Json<RemoveRequest>,
) -> Response {
    if let Some(refusal) = unknown_user(&engine, &request.user) {
        return refusal;
    }
    let url = at_hosted_address(&engine, &request.url);
    let url = url.trim_end_matches('/').to_owned();
    let dir = engine.config.data_dir.clone();
    let user = request.user.clone();
    let removed = datadir::blocking(move || {
        datadir::update(&dir, FILE, |all: &mut UserFilters| {
            let mine = all.get_mut(&user)?;
            let before = mine.len();
            mine.retain(|e| e.url.trim_end_matches('/') != url);
            (mine.len() != before).then_some(())
        })
    })
    .await;
    match removed {
        Ok(Some(())) => {
            prune(&engine);
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, "not subscribed").into_response(),
        Err(err) => failed(err),
    }
}

/// `GET /users/subscriptions/preview?url=&key=[&user=]`: for the subscribe page, the host's
/// metadata for the filter (from its index, verified with `key`), the key's fingerprint, whether
/// it can be subscribed and why not, and for an outside filter the user's count and cap. The
/// release is checked at the subscription. An outside host is fetched only for a user who may
/// subscribe to it, within the fetch budget.
pub async fn preview(
    State(engine): State<Arc<Engine>>,
    Query(query): Query<PreviewQuery>,
) -> Response {
    let url = match address::filter_url(&query.url) {
        Ok(url) => at_hosted_address(&engine, &url),
        Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
    };
    let entry = UserFilter {
        url,
        key: query.key.clone(),
        outside: false,
    };
    let s = match entry.subscription() {
        Ok(s) => s,
        Err(err) => return (StatusCode::BAD_REQUEST, err).into_response(),
    };
    let outside = !trusted_origin(&engine, &s);
    // Only a user of this node may take on an outside filter; a name that is none counts as
    // nobody.
    let user = query
        .user
        .as_deref()
        .filter(|user| users::exists(&engine, user).unwrap_or(false));
    let mut reason = match user {
        Some(user) => refusal(&engine, user, &s),
        None if outside => {
            Some("log in to subscribe to a filter outside this node's trusted network")
        }
        None => host_refusal(&engine, &s),
    };
    // Nothing is fetched from a host this node does not trust at that address, unless a user
    // who may subscribe to it asks, within the fetch budget, and the host is at a public address.
    let fetchable = match (outside, user) {
        (false, _) => host_refusal(&engine, &s).is_none(),
        (true, Some(user)) if reason.is_none() => {
            if !outside::fetchable(&engine, &s) {
                reason = Some(address::NOT_PUBLIC);
            } else {
                reason = outside::fetch_budget(&engine, user);
                if reason.is_none() && !outside::public_host(&engine, &s).await {
                    reason = Some(address::NOT_PUBLIC);
                }
            }
            reason.is_none()
        }
        (true, _) => false,
    };
    let outside_count = match user {
        Some(user) if outside => Some(outside::count(&engine, user)),
        _ => None,
    };
    let filter = match fetchable {
        false => None,
        true => {
            let http = match outside {
                true => engine.outside_http.clone(),
                false => user_client(),
            };
            let url = format!("{}/filters", local::maintainer(&s));
            let index = tokio::time::timeout(USER_FETCH_DEADLINE, metadata::get(&http, &url));
            let index = match index.await {
                Ok(Ok(index)) => index,
                Ok(Err(err)) => {
                    tracing::debug!("filter index for a preview: {err}");
                    None
                }
                Err(_) => None,
            };
            let index = index
                .filter(|index| signing::verify_filter_index(index, &query.key))
                .map(metadata::bounded);
            index.and_then(|index| index.filters.into_iter().find(|f| f.name == s.filter))
        }
    };
    let reason = reason.or_else(|| {
        filter
            .as_ref()
            .filter(|f| f.tier == Tier::Block)
            .map(|_| BLOCK_REFUSED)
    });
    Json(Preview {
        filter,
        fingerprint: query.key.chars().take(8).collect(),
        host_key: query.key,
        subscribable: reason.is_none(),
        reason,
        outside: outside_count,
    })
    .into_response()
}

/// The refusal when `user` is not a user of this node.
fn unknown_user(engine: &Engine, user: &str) -> Option<Response> {
    match users::exists(engine, user) {
        Ok(true) => None,
        Ok(false) => {
            Some((StatusCode::BAD_REQUEST, "user: not a user of this node").into_response())
        }
        Err(err) => Some(failed(err)),
    }
}

/// The 500 of a failed read or write; the error is logged, the caller learns no more.
fn failed(err: String) -> Response {
    tracing::error!("{err}");
    (StatusCode::INTERNAL_SERVER_ERROR, "the engine failed").into_response()
}

/// All fetches of one preview or subscription together: the web gives up on the engine after
/// 12 s, so the engine stops working for it before then.
const USER_FETCH_DEADLINE: Duration = Duration::from_secs(10);

/// The client for fetches a user starts (preview, subscribe) from a trusted host: no
/// redirects, and bounded so a slow address cannot hold the request. An outside host is
/// fetched with `engine.outside_http` (`address::client`). Also the client for filters a peer's
/// search names (`peer_filters`), which come from trusted hosts only.
pub(crate) fn user_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(30))
        .build()
        .expect("TLS backend already built the engine's client at start")
}

/// Why a user cannot subscribe to a block filter (D0059).
const BLOCK_REFUSED: &str = "block filters are not a user's choice";

/// The host's `GET /filters` index, when it serves one, must be signed by the filter's key and
/// must not name the filter a block filter.
async fn index_check(
    http: &reqwest::Client,
    s: &Subscription,
) -> Result<(), (StatusCode, &'static str)> {
    let origin = local::maintainer(s);
    let Ok(Some(index)) = metadata::get(http, &format!("{origin}/filters")).await else {
        return Ok(());
    };
    if !signing::verify_filter_index(&index, &signing::encode_key(&s.key)) {
        let reason = "the host's filter index is not signed by this key";
        return Err((StatusCode::BAD_GATEWAY, reason));
    }
    let named = index.filters.iter().find(|f| f.name == s.filter);
    if named.is_some_and(|f| f.tier == Tier::Block) {
        return Err((StatusCode::FORBIDDEN, BLOCK_REFUSED));
    }
    Ok(())
}

/// Holds `s` with `release` unless the node or the users' filters hold it already.
/// False when the filter has no free name.
fn hold(engine: &Engine, s: Subscription, release: VerifiedRelease) -> bool {
    let node = engine.filters.read().unwrap();
    let mut held = engine.user_filters.write().unwrap();
    if node.iter().any(|f| same(&f.subscription, &s)) {
        return true;
    }
    let position = held.iter().position(|f| same(&f.subscription, &s));
    let i = match position {
        Some(i) => i,
        None => {
            if !add(&engine.config, &node, &mut held, s) {
                return false;
            }
            held.len() - 1
        }
    };
    let dir = engine.config.data_dir.join("releases").join(&held[i].name);
    if let Err(err) = subscription::save(&dir, &release) {
        tracing::error!("filter {}: saving the release failed: {err}", held[i].name);
    }
    held[i].release = Some(Arc::new(release));
    true
}

/// Drops held user filters no user subscribes to any more.
fn prune(engine: &Engine) {
    let all: UserFilters = datadir::load(&engine.config.data_dir, FILE).unwrap_or_default();
    let wanted: Vec<Subscription> = all
        .values()
        .flatten()
        .filter_map(|e| e.subscription().ok())
        .collect();
    let mut held = engine.user_filters.write().unwrap();
    held.retain(|f| wanted.iter().any(|w| same(w, &f.subscription)));
}
