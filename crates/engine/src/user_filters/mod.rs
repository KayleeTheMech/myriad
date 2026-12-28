//! Filters users subscribe to themselves (D0059, D0078): stored with the user in
//! `$MYRIAD_DATA_DIR/user-filters.json`, fetched once per node every
//! `MYRIAD_USER_FILTER_POLL_HOURS`, and applied by the engine to that user's requests only, never
//! node-wide (`/filters` holds none of them; block is never a user's choice, D0059). While a
//! filter's host is not trusted, its subscription stays stored but is neither fetched nor applied
//! (D0059), unless the user subscribed from outside the trusted network (`outside`, D0060): then it
//! applies to that user until the maintainer bars them.

mod address;
mod checks;
mod endpoints;
mod outside;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use common::subscription::{self, Subscription};

use crate::config::Config;
use crate::datadir;
use crate::filters::{self, Extra, Subscribed};
use crate::state::Engine;

pub(crate) use address::client as outside_client;
pub(crate) use checks::{
    at_public_address, own_origin, peer_origin, trusted_origin, trusted_origins,
};
pub(crate) use endpoints::user_client;
pub use endpoints::{preview, remove, subscribe, subscriptions};
use outside::BARRED_TEXT;
pub use outside::{Outside, bar, count as outside_count, users as outside_users};

/// `user-filters.json`: each user's subscriptions, by user name.
const FILE: &str = "user-filters";

/// One filter a user subscribes to: always a label filter, which ranks only when a search
/// chooses it. A `use` stored by an earlier build is ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserFilter {
    /// The filter's URL, `<host origin>/filters/<name>`.
    pub url: String,
    /// The host's key, which signs the filter's releases and index.
    pub key: String,
    /// Subscribed while the host was outside the trusted network; set by the engine, never read
    /// from a request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outside: bool,
}

pub type UserFilters = BTreeMap<String, Vec<UserFilter>>;

impl UserFilter {
    fn subscription(&self) -> Result<Subscription, String> {
        // A locator's `#key=…` fragment, should one reach here, is not part of the URL.
        let url = self.url.split('#').next().unwrap_or_default();
        let entry = format!("{} {} label", url.trim_end_matches('/'), self.key);
        let mut parsed = subscription::parse_subscriptions(&entry)?;
        parsed.pop().ok_or_else(|| "no filter".to_owned())
    }
}

/// The users' filters the node does not subscribe to itself, each once, with kept releases;
/// named after the node's filters (`filters::local_name`).
pub fn load(config: &Config, node: &[Subscribed]) -> Result<Vec<Subscribed>, String> {
    let all: UserFilters = datadir::load(&config.data_dir, FILE)?;
    let mut held: Vec<Subscribed> = Vec::new();
    for entry in all.values().flatten() {
        let Ok(s) = entry.subscription() else {
            continue;
        };
        add(config, node, &mut held, s);
    }
    Ok(held)
}

/// One of a user's filters as this node names it.
pub struct Listed {
    pub subscription: Subscription,
    /// A user filter held for them; false for a node filter the node subscribes to itself.
    pub own: bool,
    /// Subscribed from outside the trusted network.
    pub outside: bool,
    /// Why an own filter is neither fetched nor applied now.
    pub paused: Option<&'static str>,
}

/// `user`'s filters as this node names them: a node filter where the node subscribes to the same
/// URL and key, else the user filter held for it. An own filter is paused while its host is not
/// trusted now (`checks::trusted_origin`, the check that admitted the subscription), or, when
/// it was subscribed from outside the trusted network, while the user is barred. It stays stored
/// with its last release held.
pub fn of(engine: &Engine, user: &str) -> Vec<Listed> {
    let all: UserFilters = datadir::load(&engine.config.data_dir, FILE).unwrap_or_else(|err| {
        tracing::error!("{err}");
        UserFilters::new()
    });
    let entries = all.get(user).cloned().unwrap_or_default();
    let barred = outside::barred_users(engine).contains(user);
    let node = engine.filters.read().unwrap();
    let held = engine.user_filters.read().unwrap();
    entries
        .iter()
        .filter_map(|entry| Some((entry, entry.subscription().ok()?)))
        .filter_map(|(entry, s)| {
            let listed = |f: &Subscribed, own: bool, paused| Listed {
                subscription: f.named(),
                own,
                outside: entry.outside,
                paused,
            };
            if let Some(f) = node.iter().find(|f| same(&f.subscription, &s)) {
                return Some(listed(f, false, None));
            }
            let f = held.iter().find(|f| same(&f.subscription, &s))?;
            let paused = match (entry.outside, barred) {
                (true, true) => Some(BARRED_TEXT),
                (true, false) => None,
                (false, _) => (!checks::trusted_origin(engine, &s)).then_some(PAUSED),
            };
            Some(listed(f, true, paused))
        })
        .collect()
}

/// What a user's filter says while its host is not trusted (see [`of`]).
pub const PAUSED: &str = "This node does not trust the filter's host at this address now (its node is suspended, no longer high trust or no longer a peer, or names another address). The subscription is kept; the filter is neither fetched nor applied until trust returns";

/// `user`'s own filters, not the paused ones.
fn active(engine: &Engine, user: &str) -> Vec<Subscription> {
    of(engine, user)
        .into_iter()
        .filter(|f| f.own && f.paused.is_none())
        .map(|f| f.subscription)
        .collect()
}

/// The stored subscriptions of users not barred that were made from outside the trusted network:
/// their filters are fetched whatever their host's trust.
fn outside_wanted(engine: &Engine) -> Vec<Subscription> {
    let all: UserFilters = datadir::load(&engine.config.data_dir, FILE).unwrap_or_default();
    let barred = outside::barred_users(engine);
    all.iter()
        .filter(|(user, _)| !barred.contains(*user))
        .flat_map(|(_, entries)| entries)
        .filter(|entry| entry.outside)
        .filter_map(|entry| entry.subscription().ok())
        .collect()
}

/// `user`'s own filters the node does not hold itself, for one request's lookup.
pub fn extra(engine: &Engine, user: Option<&str>) -> Vec<Extra> {
    let Some(user) = user else {
        return Vec::new();
    };
    let own: Vec<String> = active(engine, user).into_iter().map(|s| s.filter).collect();
    let held = engine.user_filters.read().unwrap();
    held.iter()
        .filter(|f| own.contains(&f.name))
        .map(|f| (f.name.clone(), f.release.clone()))
        .collect()
}

/// `user`'s own filters a search may name to peers (D0062, D0062), by local name with the host's
/// subscription: subscribed inside the trusted network and trusted now. Never one subscribed
/// from outside it (D0060), whatever its host's trust has become since.
pub fn sendable(engine: &Engine, user: &str) -> Vec<(String, Subscription)> {
    let names: Vec<String> = of(engine, user)
        .into_iter()
        .filter(|f| f.own && !f.outside && f.paused.is_none())
        .map(|f| f.subscription.filter)
        .collect();
    let held: Vec<(String, Subscription)> = {
        let held = engine.user_filters.read().unwrap();
        held.iter()
            .filter(|f| names.contains(&f.name))
            .map(|f| (f.name.clone(), f.subscription.clone()))
            .collect()
    };
    // Checked again outside the filters' lock: `of` decides `paused` by more than this.
    held.into_iter()
        .filter(|(_, s)| checks::trusted_origin(engine, s))
        .collect()
}

/// The node's subscriptions and `user`'s own, named as this node names them.
pub fn subscriptions_for(engine: &Engine, user: Option<&str>) -> Vec<Subscription> {
    let mut subscriptions = engine.subscriptions();
    if let Some(user) = user {
        subscriptions.extend(active(engine, user));
    }
    subscriptions
}

/// How often a paused filter's host is checked for trust again; the peers' info that decides it
/// comes every minute.
const RESUME_CHECK: Duration = Duration::from_secs(60);

/// Fetches the users' filters now and every `MYRIAD_USER_FILTER_POLL_HOURS`, and a paused filter
/// as soon as its host is trusted again.
pub async fn run(engine: Arc<Engine>) {
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(120))
        .build()
        .expect("TLS backend already built the engine's client at start");
    let mut waiting = HashSet::new();
    let mut last: Option<Instant> = None;
    loop {
        let due = last.is_none_or(|at| at.elapsed() >= engine.config.user_filter_poll);
        if due {
            last = Some(Instant::now());
        }
        poll(&engine, &http, due, &mut waiting).await;
        tokio::time::sleep(engine.config.user_filter_poll.min(RESUME_CHECK)).await;
    }
}

/// One tick of [`run`]. Only filters whose host is trusted now, or that an unbarred user
/// subscribed to from outside the trusted network, are fetched: all of them when `due`,
/// else those in `waiting`, the URLs seen paused since they were last fetched. A paused filter's
/// URL joins `waiting`; a fetched one leaves it. An outside filter's host is a user's pick: it is
/// fetched with `engine.outside_http`, which connects to publicly routable addresses only.
async fn poll(engine: &Engine, http: &reqwest::Client, due: bool, waiting: &mut HashSet<String>) {
    let held: Vec<Subscription> = {
        let held = engine.user_filters.read().unwrap();
        held.iter().map(|f| f.subscription.clone()).collect()
    };
    let wanted = outside_wanted(engine);
    let (live, paused_now): (Vec<_>, Vec<_>) = held
        .iter()
        .partition(|s| checks::trusted_origin(engine, s) || wanted.iter().any(|w| same(w, s)));
    waiting.extend(paused_now.into_iter().map(|s| s.url.clone()));
    let (mut trusted, mut outside) = (HashSet::new(), HashSet::new());
    for s in live {
        if !(due || waiting.contains(&s.url)) {
            continue;
        }
        if checks::trusted_origin(engine, s) {
            trusted.insert(s.url.clone());
        } else if outside::fetchable(engine, s) {
            outside.insert(s.url.clone());
        }
    }
    waiting.retain(|url| !trusted.contains(url) && !outside.contains(url));
    let held = &engine.user_filters;
    if !trusted.is_empty() {
        filters::fetch_releases(engine, held, http, |s| trusted.contains(&s.url)).await;
    }
    if !outside.is_empty() {
        let outside_http = &engine.outside_http;
        filters::fetch_releases(engine, held, outside_http, |s| outside.contains(&s.url)).await;
    }
}

/// Adds `s` to `held` unless the node or `held` has it already, under a name kept across
/// restarts (`filters::kept_names`). False when no name is free.
fn add(config: &Config, node: &[Subscribed], held: &mut Vec<Subscribed>, s: Subscription) -> bool {
    let known = node.iter().chain(held.iter());
    if known.clone().any(|f| same(&f.subscription, &s)) {
        return true;
    }
    let taken: Vec<&str> = known.map(|f| f.name.as_str()).collect();
    let kept = filters::kept_names(config).get(&s.url).cloned();
    let Some(name) = filters::local_name(&taken, &s, kept.as_deref()) else {
        tracing::warn!("filter {}: no free local name", s.url);
        return false;
    };
    filters::keep_name(config, &s.url, &name);
    held.push(Subscribed {
        release: filters::kept_release(config, &s, &name),
        subscription: s,
        name,
        from_host: false,
        answers: filters::Answers::default(),
        inherited: false,
    });
    true
}

fn same(subscription: &Subscription, other: &Subscription) -> bool {
    subscription.url == other.url && subscription.key == other.key
}

#[cfg(test)]
mod tests;
