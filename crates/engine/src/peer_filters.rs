//! The filters a peer's search names (D0062, D0062): resolved to filters this node holds, else
//! fetched as a signed release from an origin this node trusts for the filter's key and kept in
//! memory. At most one new fetch per `MYRIAD_PEER_FILTER_FETCH_SECS`, node-wide; one over it is
//! skipped as `rate_limit`. No URL from a request is ever fetched: the origin comes from this
//! node's own configuration and its high-trust peers (`user_filters::trusted_origins`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ed25519_dalek::VerifyingKey;

use common::filters::is_filter_name;
use common::subscription::{self, Subscription, VerifiedRelease};
use common::{
    FilterId, FiltersReport, MAX_REQUEST_FILTERS, SearchFilters, SkipReason, SkippedFilter, Tier,
    signing,
};

use crate::filters::Choice;
use crate::peers::{high_trust_now, unix_now};
use crate::state::Engine;
use crate::user_filters;

/// How long a failed fetch of a filter is not tried again, so a bogus name cannot spend the
/// node's fetches again and again.
pub const FAILED_FOR: Duration = Duration::from_secs(600);

/// The filters fetched for peers' searches, and the fetches running and failed.
#[derive(Default)]
pub struct PeerFilters {
    entries: HashMap<FilterId, Cached>,
    in_flight: HashSet<FilterId>,
    failed: HashMap<FilterId, Instant>,
}

struct Cached {
    name: String,
    release: Arc<VerifiedRelease>,
    fetched_at: Instant,
    used_at: Instant,
}

/// The name a cached filter has in `/filters` and the index: `peer.<key>.<name>`. The dots keep
/// it apart from every name of the node's own filters.
pub fn cache_name(id: &FilterId) -> String {
    format!("peer.{}.{}", id.key, id.filter)
}

/// Whether a request's filters are well formed: at most `MAX_REQUEST_FILTERS`, each key a key,
/// each name a filter name, no filter named twice (in one vector or both).
pub fn valid(filters: &SearchFilters) -> bool {
    let mut seen = HashSet::new();
    filters.len() <= MAX_REQUEST_FILTERS
        && filters.all().all(|id| {
            signing::decode_key(&id.key).is_some() && is_filter_name(&id.filter) && seen.insert(id)
        })
}

/// Each named filter, in request order, with whether it favors and its local name or why it is
/// skipped. Only a `signer` that is a peer high trust to this node now gets more than the node's
/// own filters (plan question 3).
pub fn resolve_all(
    engine: &Arc<Engine>,
    filters: &SearchFilters,
    signer: &VerifyingKey,
) -> Vec<(FilterId, bool, Result<String, SkipReason>)> {
    let may_fetch = high_trust_now(engine).iter().any(|(_, key)| key == signer);
    let favor = filters.favor.iter().map(|id| (id, true));
    let disfavor = filters.disfavor.iter().map(|id| (id, false));
    favor
        .chain(disfavor)
        .map(|(id, favors)| (id.clone(), favors, resolve(engine, id, may_fetch)))
        .collect()
}

/// The index's choice for resolved filters: exactly those, the others in neither.
pub fn choice(resolved: &[(FilterId, bool, Result<String, SkipReason>)]) -> Choice {
    let mut choice = Choice::default();
    for (_, favors, name) in resolved {
        if let Ok(name) = name {
            let side = if *favors {
                &mut choice.favor
            } else {
                &mut choice.disfavor
            };
            side.push(name.clone());
        }
    }
    choice
}

/// The answer's report: a resolved filter the index named `unheld` is `not_in_index`.
pub fn report(
    resolved: Vec<(FilterId, bool, Result<String, SkipReason>)>,
    unheld: &[String],
) -> FiltersReport {
    let mut report = FiltersReport::default();
    for (id, _, name) in resolved {
        match name {
            Ok(name) if !unheld.contains(&name) => report.applied.push(id),
            Ok(_) => report.skipped.push(SkippedFilter {
                id,
                reason: SkipReason::NotInIndex,
            }),
            Err(reason) => report.skipped.push(SkippedFilter { id, reason }),
        }
    }
    report
}

/// One named filter: a node filter of the same key and name with a release; for a high-trust
/// signer (`may_fetch`) else a cached one, else a copy of a user's filter held from a trusted
/// origin, else a fetch from an origin this node trusts for the key, else `unknown_host`.
fn resolve(engine: &Arc<Engine>, id: &FilterId, may_fetch: bool) -> Result<String, SkipReason> {
    let key = signing::decode_key(&id.key).ok_or(SkipReason::UnknownHost)?;
    let same = |s: &Subscription| s.key == key && s.filter == id.filter && s.tier == Tier::Label;
    {
        let node = engine.filters.read().unwrap();
        let held = node
            .iter()
            .find(|f| same(&f.subscription) && f.release.is_some());
        if let Some(f) = held {
            return Ok(f.name.clone());
        }
    }
    // A signer this node does not trust high gets only the node's own filters, which
    // `/federation/info` names anyway: the cache would tell it what high-trust peers' searches
    // named lately, a user's filter what this node's users subscribe to (PQ39).
    if !may_fetch {
        return Err(SkipReason::NotHeld);
    }
    let now = unix_now();
    let cached = {
        let mut cache = engine.peer_filters.lock().unwrap();
        match cache.entries.get_mut(id) {
            Some(entry) if entry.release.bloom.manifest().expires_at > now => {
                entry.used_at = Instant::now();
                let stale = entry.fetched_at.elapsed() >= engine.config.subscription_poll;
                Some((entry.name.clone(), stale))
            }
            Some(_) => {
                cache.entries.remove(id);
                None
            }
            None => None,
        }
    };
    if let Some((name, stale)) = cached {
        // The held copy stays applied until a new one arrives.
        if stale {
            start_fetch(engine, id, &key);
        }
        return Ok(name);
    }
    let user_held = {
        let held = engine.user_filters.read().unwrap();
        let found = held.iter().find(|f| same(&f.subscription));
        found.and_then(|f| Some((f.subscription.clone(), f.release.clone()?)))
    };
    if let Some((subscription, release)) = user_held
        && release.bloom.manifest().expires_at > now
        && user_filters::trusted_origin(engine, &subscription)
    {
        let mut cache = engine.peer_filters.lock().unwrap();
        return Ok(insert(
            &mut cache,
            engine.config.peer_filters_max,
            id,
            release,
        ));
    }
    Err(start_fetch(engine, id, &key))
}

/// Starts a fetch of `id` in the background unless one runs, it failed within `FAILED_FOR`, or
/// the node's fetch limiter has no token. The reason the filter is skipped for now.
fn start_fetch(engine: &Arc<Engine>, id: &FilterId, key: &VerifyingKey) -> SkipReason {
    let origins = user_filters::trusted_origins(engine, key);
    let subscriptions: Vec<Subscription> = origins
        .iter()
        .filter_map(|origin| {
            let entry = format!("{origin}/filters/{} {} label", id.filter, id.key);
            subscription::parse_subscriptions(&entry).ok()?.pop()
        })
        .collect();
    if subscriptions.is_empty() {
        return SkipReason::UnknownHost;
    }
    {
        let mut cache = engine.peer_filters.lock().unwrap();
        if cache.in_flight.contains(id) {
            return SkipReason::Fetching;
        }
        if cache
            .failed
            .get(id)
            .is_some_and(|at| at.elapsed() < FAILED_FOR)
        {
            return SkipReason::FetchFailed;
        }
        if engine.peer_filter_fetches.check().is_err() {
            return SkipReason::RateLimit;
        }
        cache.in_flight.insert(id.clone());
    }
    tokio::spawn(fetch(engine.clone(), id.clone(), subscriptions));
    SkipReason::Fetching
}

/// Fetches `id` from each of its trusted origins in turn until one serves a valid label-tier
/// release, with the subscriber checks of a user's filter (`subscription::fetch`).
async fn fetch(engine: Arc<Engine>, id: FilterId, subscriptions: Vec<Subscription>) {
    let http = user_filters::user_client();
    let mut fetched = None;
    for s in &subscriptions {
        let label_cap = engine.config.label_cap;
        match subscription::fetch(&http, s, None, unix_now(), label_cap).await {
            Ok(Some(release)) if release.bloom.manifest().tier == Tier::Label => {
                fetched = Some(release);
                break;
            }
            Ok(_) => tracing::warn!("{}: not a label-tier release", s.url),
            Err(err) => tracing::warn!("{}: {err}", s.url),
        }
    }
    let mut cache = engine.peer_filters.lock().unwrap();
    cache.in_flight.remove(&id);
    match fetched {
        Some(release) => {
            // The filter and its host, never the peer that asked or the query.
            tracing::info!(
                key = id.key,
                filter = id.filter,
                "fetched a filter for peers' searches"
            );
            cache.failed.remove(&id);
            insert(
                &mut cache,
                engine.config.peer_filters_max,
                &id,
                Arc::new(release),
            );
        }
        None => {
            cache.failed.retain(|_, at| at.elapsed() < FAILED_FOR);
            cache.failed.insert(id, Instant::now());
        }
    }
}

/// Keeps `release` for `id`, dropping the least recently used beyond `max`; its cache name.
fn insert(
    cache: &mut PeerFilters,
    max: usize,
    id: &FilterId,
    release: Arc<VerifiedRelease>,
) -> String {
    let name = cache_name(id);
    let now = Instant::now();
    let entry = Cached {
        name: name.clone(),
        release,
        fetched_at: now,
        used_at: now,
    };
    cache.entries.insert(id.clone(), entry);
    while cache.entries.len() > max {
        let oldest = (cache.entries.iter())
            .min_by_key(|(_, entry)| entry.used_at)
            .map(|(id, _)| id.clone());
        let Some(oldest) = oldest else { break };
        cache.entries.remove(&oldest);
    }
    name
}

/// The cached filters that have not expired, by cache name, for `/filters`.
pub fn held(engine: &Engine) -> Vec<(String, Arc<VerifiedRelease>)> {
    let now = unix_now();
    let cache = engine.peer_filters.lock().unwrap();
    (cache.entries.values())
        .filter(|entry| entry.release.bloom.manifest().expires_at > now)
        .map(|entry| (entry.name.clone(), Arc::clone(&entry.release)))
        .collect()
}

#[cfg(test)]
mod tests;
