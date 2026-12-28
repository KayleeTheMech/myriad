//! Whether a user may subscribe to a filter: the host's trust and the caps.

use ed25519_dalek::VerifyingKey;

use common::signing;
use common::subscription::Subscription;

use super::{FILE, UserFilters, outside};
use crate::state::Engine;
use crate::{datadir, local, peers};

/// `url` at `MYRIAD_HOSTED_FILTERS_URL` when it names this node's own filters by their public
/// address (`MYRIAD_PUBLIC_FILTERS_URL`, D0067), else as given: the engine fetches and tags its
/// own filters where it reaches them, which its public name inside the container may not be, and
/// one filter keeps one URL. Both addresses are the operator's, so no user picks where anything
/// is fetched.
pub(super) fn at_hosted_address(engine: &Engine, url: &str) -> String {
    let config = &engine.config;
    moved(url, &config.public_filters_url, &config.hosted_filters_url)
}

/// `url` at `MYRIAD_PUBLIC_FILTERS_URL` when it names this node's own filters at
/// `MYRIAD_HOSTED_FILTERS_URL`, else as given: the address users of other nodes can subscribe at.
pub(crate) fn at_public_address(engine: &Engine, url: &str) -> String {
    let config = &engine.config;
    moved(url, &config.hosted_filters_url, &config.public_filters_url)
}

/// `url` with the origin `to` when its origin is `from`'s; as given otherwise or without both.
fn moved(url: &str, from: &Option<reqwest::Url>, to: &Option<reqwest::Url>) -> String {
    let (Some(from), Some(to)) = (from, to) else {
        return url.to_owned();
    };
    match reqwest::Url::parse(url) {
        Ok(parsed) if parsed.origin() == from.origin() => {
            format!("{}{}", to.origin().ascii_serialization(), parsed.path())
        }
        _ => url.to_owned(),
    }
}

/// Why `s` cannot be subscribed by `user` now, or `None`: [`host_refusal`], then the user's
/// and the node's caps.
pub(super) fn refusal(engine: &Engine, user: &str, s: &Subscription) -> Option<&'static str> {
    if let Some(reason) = host_refusal(engine, s) {
        return Some(reason);
    }
    let all: UserFilters = datadir::load(&engine.config.data_dir, FILE).unwrap_or_default();
    cap_refusal(engine, &all, user, s)
}

/// The caps, against the stored subscriptions `all`: the user's own (`MYRIAD_MAX_USER_FILTERS`),
/// those from outside the trusted network (`MYRIAD_OUTSIDE_FILTERS_PER_USER`, refused for a
/// barred user) and the distinct filters users hold on this node
/// (`MYRIAD_MAX_USER_FILTERS_NODE`). Checked before the fetch and again where the subscription is
/// stored, so concurrent requests cannot pass.
pub(super) fn cap_refusal(
    engine: &Engine,
    all: &UserFilters,
    user: &str,
    s: &Subscription,
) -> Option<&'static str> {
    let mine = all.get(user).map(Vec::as_slice).unwrap_or_default();
    if mine.iter().any(|entry| entry.url == s.url) {
        return Some("subscribed already");
    }
    if mine.len() >= engine.config.max_user_filters {
        return Some("as many filters as a user may subscribe to (MYRIAD_MAX_USER_FILTERS)");
    }
    if !trusted_origin(engine, s) {
        if outside::barred_users(engine).contains(user) {
            return Some(
                "this node's maintainer barred you from filters outside its trusted network",
            );
        }
        if outside::used(all, user) >= engine.config.outside_filters_per_user {
            return Some(
                "as many filters outside the trusted network as a user may subscribe to (MYRIAD_OUTSIDE_FILTERS_PER_USER)",
            );
        }
    }
    let key = signing::encode_key(&s.key);
    let mut distinct: Vec<(&str, &str)> = all
        .values()
        .flatten()
        .map(|e| (e.url.as_str(), e.key.as_str()))
        .collect();
    distinct.sort_unstable();
    distinct.dedup();
    let new = !distinct.contains(&(s.url.as_str(), key.as_str()));
    if new && distinct.len() >= engine.config.max_user_filters_node {
        return Some(
            "as many filters as this node's users may hold (MYRIAD_MAX_USER_FILTERS_NODE)",
        );
    }
    None
}

/// Why no user can subscribe to `s`, or `None`, decided before anything is fetched. A key that
/// changed at a URL of the node's own filters is refused (D0059); only the node's filters count
/// here, so the answer says nothing of other users' subscriptions. A host this node does not
/// trust ([`trusted_origin`]) is for a logged-in user to take on (D0060): see [`cap_refusal`] and
/// the anonymous refusal in the preview.
pub(super) fn host_refusal(engine: &Engine, s: &Subscription) -> Option<&'static str> {
    let node = engine.filters.read().unwrap();
    node.iter()
        .any(|f| f.subscription.url == s.url && f.subscription.key != s.key)
        .then_some("the filter's key changed at this URL; ask its host")
}

/// Whether `s`'s key is one this node trusts at `s`'s origin: a configured subscription's key at
/// that subscription's origin, this node's own hosted index key at `MYRIAD_HOSTED_FILTERS_URL`,
/// or the `filters_key` at its `filters_url` of a peer that is high trust now (configured high or
/// certified sibling, not suspended). The same key at another address is refused, so a copy
/// of its signed files elsewhere gets no tags and the engine fetches from no address a user
/// picks.
pub(crate) fn trusted_origin(engine: &Engine, s: &Subscription) -> bool {
    trusted_origins(engine, &s.key).contains(&local::maintainer(s))
}

/// The origins (`scheme://host[:port]`) this node trusts for filters signed by `key`, the other
/// way round of [`trusted_origin`]: the origin of each configured subscription with that key,
/// `MYRIAD_HOSTED_FILTERS_URL` when it is the hosted index's key, and the `filters_url` of each
/// peer that is high trust now and announces it as its `filters_key`. Every address is the
/// operator's or a high-trust peer's, never one a request names.
pub(crate) fn trusted_origins(engine: &Engine, key: &VerifyingKey) -> Vec<String> {
    let encoded = signing::encode_key(key);
    let origin_of = |url: &str| {
        let origin = reqwest::Url::parse(url).ok()?.origin();
        origin.is_tuple().then(|| origin.ascii_serialization())
    };
    let mut origins: Vec<String> = (engine.config.subscriptions.iter())
        .filter(|c| c.key == *key)
        .map(local::maintainer)
        .collect();
    let hosted = (engine.hosted.lock().unwrap().as_ref()).is_some_and(|i| i.host_key == encoded);
    if hosted && let Some(url) = &engine.config.hosted_filters_url {
        origins.extend(origin_of(url.as_str()));
    }
    let high = peers::high_trust_now(engine);
    let runtime = engine.runtime.lock().unwrap();
    for (i, _) in high {
        let Some((info, _)) = runtime[i].info.as_ref() else {
            continue;
        };
        if info.filters_key.as_deref() == Some(encoded.as_str()) {
            origins.extend(info.filters_url.as_deref().and_then(origin_of));
        }
    }
    let mut seen = std::collections::HashSet::new();
    origins.retain(|origin| seen.insert(origin.clone()));
    origins
}

/// Whether `url` has the origin `origin`.
fn at(url: &str, origin: &str) -> bool {
    reqwest::Url::parse(url).is_ok_and(|url| url.origin().ascii_serialization() == origin)
}

/// Whether `s` is one of this node's own filters: its key is the hosted index's key at
/// `MYRIAD_HOSTED_FILTERS_URL`.
pub(crate) fn own_origin(engine: &Engine, s: &Subscription) -> bool {
    let origin = local::maintainer(s);
    let key = signing::encode_key(&s.key);
    engine.hosted.lock().unwrap().as_ref().is_some_and(|index| {
        let url = engine.config.hosted_filters_url.as_ref();
        index.host_key == key && url.is_some_and(|url| at(url.as_str(), &origin))
    })
}

/// Whether `s`'s key is the `filters_key` at its `filters_url` of a peer that is high trust now.
pub(crate) fn peer_origin(engine: &Engine, s: &Subscription) -> bool {
    let origin = local::maintainer(s);
    let key = signing::encode_key(&s.key);
    let high = peers::high_trust_now(engine);
    let runtime = engine.runtime.lock().unwrap();
    high.into_iter().any(|(i, _)| {
        let info = runtime[i].info.as_ref().map(|(info, _)| info);
        info.is_some_and(|info| {
            info.filters_key.as_deref() == Some(&key)
                && info
                    .filters_url
                    .as_deref()
                    .is_some_and(|url| at(url, &origin))
        })
    })
}
