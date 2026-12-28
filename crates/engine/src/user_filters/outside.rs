//! Filters outside the trusted network (D0060): a logged-in user may subscribe to a filter whose
//! host this node does not trust, up to `MYRIAD_OUTSIDE_FILTERS_PER_USER`. Such a filter is
//! fetched and applied on this node only; no request to a peer carries it. The maintainer may bar
//! a user, which pauses their outside filters and refuses new ones; the bars are kept in
//! `$MYRIAD_DATA_DIR/outside-barred.json`.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode, response::IntoResponse, response::Response};
use serde::{Deserialize, Serialize};

use common::subscription::Subscription;

use super::{FILE, UserFilters, address};
use crate::datadir;
use crate::state::Engine;

const BARRED: &str = "outside-barred";

/// What a barred user's outside filters say.
pub(super) const BARRED_TEXT: &str = "This node's maintainer barred you from filters outside its trusted network. The subscription is kept; the filter is neither fetched nor applied";

/// A user's outside filters against the cap, for the pages.
#[derive(Debug, Serialize)]
pub struct Outside {
    pub used: usize,
    pub cap: usize,
}

pub(super) fn barred_users(engine: &Engine) -> BTreeSet<String> {
    datadir::load(&engine.config.data_dir, BARRED).unwrap_or_else(|err| {
        tracing::error!("{err}");
        BTreeSet::new()
    })
}

/// How many of `user`'s stored filters were subscribed from outside the trusted network.
pub(super) fn used(all: &UserFilters, user: &str) -> usize {
    let mine = all.get(user).map(Vec::as_slice).unwrap_or_default();
    mine.iter().filter(|entry| entry.outside).count()
}

pub fn count(engine: &Engine, user: &str) -> Outside {
    let all: UserFilters = datadir::load(&engine.config.data_dir, FILE).unwrap_or_default();
    Outside {
        used: used(&all, user),
        cap: engine.config.outside_filters_per_user,
    }
}

/// Whether `s`'s host looks public now, so a refusal can say why before anything is fetched:
/// always when `MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS` allows private hosts, else when the URL's
/// host passes [`address::host_refusal`] and every address its name resolves to is publicly
/// routable. Only the message depends on it: the fetch itself goes through
/// [`address::client`], which checks the addresses it connects to.
pub(super) async fn public_host(engine: &Engine, s: &Subscription) -> bool {
    if engine.config.outside_filters_private_hosts {
        return true;
    }
    if address::host_refusal(&s.url).is_some() {
        return false;
    }
    let Ok(url) = reqwest::Url::parse(&s.url) else {
        return false;
    };
    match url.host_str() {
        Some(host) if address::ip_literal(host).is_some() => true,
        Some(host) => address::public_addresses(host).await.is_some(),
        None => false,
    }
}

/// Whether the outside host of the stored `s` may be fetched by the poll: an IP-literal host
/// never reaches the resolver, so it is judged here; a name is judged at connect time.
pub(super) fn fetchable(engine: &Engine, s: &Subscription) -> bool {
    engine.config.outside_filters_private_hosts || address::host_refusal(&s.url).is_none()
}

/// Counts one request of `user` that makes the engine fetch a host outside the trusted network
/// (a preview or a subscription), against `MYRIAD_OUTSIDE_FETCHES_PER_USER_HOUR` and the node's
/// `MYRIAD_OUTSIDE_FETCHES_PER_HOUR`; the refusal when either is spent.
pub(super) fn fetch_budget(engine: &Engine, user: &str) -> Option<&'static str> {
    if engine.outside_per_user.check_key(&user.to_owned()).is_err() {
        return Some(
            "you asked for as many filters outside the trusted network as a user may in an hour; try again later",
        );
    }
    if engine.outside_fetches.check().is_err() {
        return Some(
            "this node fetched as many filters outside its trusted network as it may in an hour; try again later",
        );
    }
    None
}

#[derive(Serialize)]
pub struct OutsideUser {
    user: String,
    /// Stored filters subscribed from outside the trusted network.
    filters: usize,
    barred: bool,
}

/// `GET /users/outside`: for the dashboard, each user who holds an outside filter or is barred.
pub async fn users(State(engine): State<Arc<Engine>>) -> Response {
    let all: UserFilters = datadir::load(&engine.config.data_dir, FILE).unwrap_or_default();
    let barred = barred_users(&engine);
    let mut names: BTreeSet<&String> = barred.iter().collect();
    names.extend(all.keys().filter(|user| used(&all, user) > 0));
    let rows: Vec<OutsideUser> = names
        .into_iter()
        .map(|user| OutsideUser {
            filters: used(&all, user),
            barred: barred.contains(user),
            user: user.clone(),
        })
        .collect();
    Json(rows).into_response()
}

#[derive(Deserialize)]
pub struct BarRequest {
    user: String,
    barred: bool,
}

/// `POST /users/outside/bar` `{user, barred}`: bars the user from filters outside the trusted
/// network, or lifts the bar. 400 for a name that is no user and holds no bar.
pub async fn bar(State(engine): State<Arc<Engine>>, Json(request): Json<BarRequest>) -> Response {
    let known = crate::users::exists(&engine, &request.user).unwrap_or(false);
    if !known && !barred_users(&engine).contains(&request.user) {
        return (StatusCode::BAD_REQUEST, "user: not a user of this node").into_response();
    }
    let dir = engine.config.data_dir.clone();
    let done = datadir::blocking(move || {
        datadir::update(&dir, BARRED, |set: &mut BTreeSet<String>| {
            let changed = if request.barred {
                set.insert(request.user)
            } else {
                set.remove(&request.user)
            };
            changed.then_some(())
        })
    })
    .await;
    match done {
        Ok(_) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => {
            tracing::error!("{err}");
            (StatusCode::INTERNAL_SERVER_ERROR, "the engine failed").into_response()
        }
    }
}
