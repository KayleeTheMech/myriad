//! Polling the subscribed filters' hosts for releases.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use common::releases::ReleaseError;
use common::subscription::{self, Subscription, VerifiedRelease};
use common::{FILTER_EVENTS, FilterEvent, FilterEventKind, Tier, signing};

use super::failover::failover;
use super::follow::{apply_delegations, follow_hosts};
use super::subscriptions::{KeptHolder, Subscribed, keep_holder, kept_holder, release_dir};
use crate::metadata;
use crate::peers::unix_now;
use crate::state::Engine;

/// Bounds one file download; a block release may be 20 MB.
const FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// Polls every `MYRIAD_SUBSCRIPTION_POLL_SECS`, the first time at start.
pub async fn run(engine: Arc<Engine>) {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(FETCH_TIMEOUT)
        .build()
        .expect("TLS backend already built the engine's client at start");
    loop {
        poll(&engine, &http).await;
        tokio::time::sleep(engine.config.subscription_poll).await;
    }
}

/// Fetches the hosts' indexes and follows them, then each subscribed filter's release, kept if
/// it is newer and passes every check. A refused release leaves the previous one in use.
pub async fn poll(engine: &Engine, http: &reqwest::Client) {
    metadata::refresh(engine, http).await;
    follow_hosts(engine);
    apply_delegations(engine);
    fetch_releases(engine, &engine.filters, http, |_| true).await;
    // A move is fetched from at the next poll.
    failover(engine, http).await;
}

/// Fetches the release of each filter in `filters` (the node's, or the users' own, D0078) that
/// `wanted` names, and keeps it if it is newer and passes every check.
pub async fn fetch_releases(
    engine: &Engine,
    filters: &RwLock<Vec<Subscribed>>,
    http: &reqwest::Client,
    wanted: impl Fn(&Subscription) -> bool,
) {
    let config = &engine.config;
    let held = |url: &str| {
        let filters = filters.read().unwrap();
        position(&filters, url).and_then(|i| filters[i].release.clone())
    };
    let subscribed: Vec<(String, Subscription, bool)> = {
        let filters = filters.read().unwrap();
        filters
            .iter()
            .filter(|f| wanted(&f.subscription))
            .map(|f| (f.name.clone(), f.subscription.clone(), f.inherited))
            .collect()
    };
    for (name, subscription, inherited) in subscribed {
        // An inherited release is no floor for the new holder's versions; the highest version
        // taken from that holder before is (D0061).
        let holder_key = signing::encode_key(&subscription.key);
        let current = if inherited {
            kept_holder(config, &name).and_then(|kept| kept.floors.get(&holder_key).copied())
        } else {
            held(&subscription.url).map(|release| release.version())
        };
        let fetched =
            subscription::fetch(http, &subscription, current, unix_now(), config.label_cap).await;
        let answered = answered(&fetched, held(&subscription.url).as_deref(), unix_now());
        {
            let mut held = filters.write().unwrap();
            if let Some(i) = position(&held, &subscription.url) {
                held[i].answers.note(answered, unix_now());
            }
        }
        let what = format!("filter {name}");
        if fetched.is_ok() {
            common::outage_recovered!(&subscription.url, what);
        }
        match fetched {
            Ok(None) => {}
            Ok(Some(release)) => {
                // Kept in memory even if saving fails; it is fetched again after a restart.
                let dir = release_dir(config, &name);
                if let Err(err) = subscription::save(&dir, &release) {
                    tracing::error!("filter {name}: saving the release failed: {err}");
                }
                tracing::info!("filter {name}: release {}", release.version());
                let version = release.version();
                if subscription.tier == Tier::Block {
                    let holder = KeptHolder {
                        key: holder_key.clone(),
                        url: subscription.url.clone(),
                        silent_since: None,
                        floors: BTreeMap::from([(holder_key, version)]),
                    };
                    keep_holder(config, &name, &holder);
                }
                let mut held = filters.write().unwrap();
                if let Some(i) = position(&held, &subscription.url) {
                    held[i].release = Some(Arc::new(release));
                    held[i].inherited = false;
                }
                drop(held);
                record(engine, &name, version);
            }
            // Names the filter and the reason only; errors carry no ids.
            Err(err) => common::outage_failed!(&subscription.url, what, err),
        }
        // A held release stays in use after it expires; this makes a frozen filter visible.
        let expired = held(&subscription.url)
            .is_some_and(|release| release.bloom.manifest().expires_at <= unix_now());
        let expiry_key = format!("{} expired", subscription.url);
        if expired {
            common::outage_failed_now!(
                &expiry_key,
                what,
                "the held release has expired and stays in use until a newer one arrives"
            );
        } else {
            common::outage_recovered!(&expiry_key, what);
        }
    }
}

/// Whether a fetch heard from the holder itself: a manifest not signed by its key, of another
/// filter, past its expiry (also the held one, offered again) or below a version taken from it
/// (versions only rise) is silence, so a stranger at the address or a replayed old answer
/// cannot keep a block filter's subscribers from moving along its order (D0061).
fn answered(
    fetched: &Result<Option<VerifiedRelease>, subscription::FetchError>,
    held: Option<&VerifiedRelease>,
    now: u64,
) -> bool {
    match fetched {
        Ok(Some(_)) => true,
        Ok(None) => held.is_none_or(|release| release.bloom.manifest().expires_at > now),
        Err(subscription::FetchError::Http(_)) => false,
        Err(subscription::FetchError::Release(err)) => !matches!(
            err,
            ReleaseError::Signature
                | ReleaseError::WrongList
                | ReleaseError::Malformed(_)
                | ReleaseError::Expired
                | ReleaseError::Rollback { .. }
        ),
    }
}

/// Index of the subscription with `url` in `filters`, which may change between polls.
fn position(filters: &[Subscribed], url: &str) -> Option<usize> {
    filters.iter().position(|f| f.subscription.url == url)
}

/// Adds a release taken to the event ring, dropping the oldest beyond `FILTER_EVENTS`.
fn record(engine: &Engine, filter: &str, version: u64) {
    let mut events = engine.events.lock().unwrap();
    if events.len() >= FILTER_EVENTS {
        events.pop_front();
    }
    events.push_back(FilterEvent {
        at: unix_now(),
        kind: FilterEventKind::Release,
        filter: filter.to_owned(),
        subject: version.to_string(),
    });
}
