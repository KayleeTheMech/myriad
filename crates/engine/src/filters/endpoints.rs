//! The routes under `/filters`: the held releases, their holders and the Bloom files.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use common::subscription::Subscription;
use common::{FilterSet, SubscribedRelease, Tier, signing};

use crate::state::Engine;
use crate::{community, peer_filters, user_filters};

/// One subscribed filter's host as `GET /filters/holders` reports it.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub struct Holder {
    /// The filter's name on this node.
    pub filter: String,
    pub url: String,
    /// Unix seconds of the last poll it answered, since this engine started.
    pub last_answer: Option<u64>,
    /// Unix seconds of the first unanswered poll after that; `None` while it answers.
    pub silent_since: Option<u64>,
    /// The held release's version and expiry; `None` without one.
    pub version: Option<u64>,
    pub expires_at: Option<u64>,
    /// The held release is the former holder's, kept past a handover.
    pub inherited: bool,
    /// For a block filter the root delegated: the rank of the holder followed, 0 for the first,
    /// and how many holders its order names (D0061).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rank: Option<usize>,
    #[serde(default)]
    pub holders: usize,
}

/// `GET /filters`: the releases held, with their default role, holder key and whether the index
/// stores them as terms, the local overrides, and the latest releases taken.
pub async fn filter_set(State(engine): State<Arc<Engine>>) -> Json<FilterSet> {
    let held: Vec<(SubscribedRelease, Subscription, bool)> = engine
        .filters
        .read()
        .unwrap()
        .iter()
        .filter_map(|f| {
            let manifest = f.release.as_ref()?.bloom.manifest().clone();
            let release = SubscribedRelease {
                default_role: f.subscription.default_role,
                local_name: (f.name != manifest.filter).then(|| f.name.clone()),
                manifest,
                holder_key: Some(signing::encode_key(&f.subscription.key)),
                in_index: false,
            };
            Some((release, f.subscription.clone(), f.from_host))
        })
        .collect();
    // Decided outside the filters' lock: the checks take the hosted index's and the peers' locks.
    let mut releases: Vec<SubscribedRelease> = held
        .into_iter()
        .map(|(mut release, subscription, from_host)| {
            release.in_index = in_index(&engine, &subscription, from_host);
            release
        })
        .collect();
    // Filters fetched for peers' searches (D0062): label filters without a default role, so they
    // act only where a search names them, and never terms in the index.
    releases.extend(
        peer_filters::held(&engine)
            .into_iter()
            .map(|(name, release)| {
                let manifest = release.bloom.manifest().clone();
                SubscribedRelease {
                    default_role: None,
                    local_name: Some(name),
                    manifest,
                    holder_key: None,
                    in_index: false,
                }
            }),
    );
    let overrides = engine.local.lock().unwrap().overrides.clone();
    let events = engine.events.lock().unwrap().iter().cloned().collect();
    Json(FilterSet {
        releases,
        overrides,
        events,
    })
}

/// Whether the index stores the filter's membership as terms (D0045): a label filter of this
/// node's own filters service, or a configured one of a high-trust peer's filters service, which
/// this node's users' votes go to. Never a block filter, a label followed from another host's
/// index, or a user's own filter.
fn in_index(engine: &Engine, subscription: &Subscription, from_host: bool) -> bool {
    subscription.tier == Tier::Label
        && (user_filters::own_origin(engine, subscription)
            || (!from_host && user_filters::peer_origin(engine, subscription)))
}

/// `GET /filters/holders`: each of the node's subscribed filters with how its host answers, for
/// the maintainer dashboard.
pub async fn holders(State(engine): State<Arc<Engine>>) -> Json<Vec<Holder>> {
    let delegations = community::delegations(&engine);
    let subscribed = engine.filters.read().unwrap();
    Json(
        subscribed
            .iter()
            .map(|f| {
                let manifest = f.release.as_ref().map(|r| r.bloom.manifest());
                let delegation = (f.subscription.tier == Tier::Block)
                    .then(|| common::community::holder(&delegations, &f.subscription.filter))
                    .flatten();
                Holder {
                    rank: delegation
                        .and_then(|d| d.rank(&signing::encode_key(&f.subscription.key))),
                    holders: delegation.map_or(0, |d| d.holders().len()),
                    filter: f.name.clone(),
                    url: f.subscription.url.clone(),
                    last_answer: f.answers.last,
                    silent_since: f.answers.silent_since,
                    version: manifest.map(|m| m.version),
                    expires_at: manifest.map(|m| m.expires_at),
                    inherited: f.inherited,
                }
            })
            .collect(),
    )
}

/// `GET /filters/{filter}/bloom`: the held release's Bloom file as fetched.
pub async fn bloom(State(engine): State<Arc<Engine>>, Path(filter): Path<String>) -> Response {
    let release = {
        let subscribed = engine.filters.read().unwrap();
        let held = subscribed.iter().find(|f| f.name == filter);
        held.and_then(|f| f.release.clone())
    };
    let release = release.or_else(|| {
        let mut cached = peer_filters::held(&engine).into_iter();
        cached.find_map(|(name, release)| (name == filter).then_some(release))
    });
    let Some(release) = release else {
        return (StatusCode::NOT_FOUND, "no release held for this filter").into_response();
    };
    (
        [(header::CONTENT_TYPE, "application/octet-stream")],
        release.bloom.bloom_bytes().to_vec(),
    )
        .into_response()
}
