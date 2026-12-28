//! Following the hosts' indexes and the root's delegations: which filters the node subscribes to.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use common::subscription::{self, Subscription};
use common::{Delegation, FilterIndex, Tier, signing, store};

use super::subscriptions::{
    Answers, FOLLOWED, Subscribed, add, excluded, kept_holder, kept_release_signed_by, release_dir,
};
use crate::config::Config;
use crate::peers::unix_now;
use crate::state::Engine;
use crate::{community, local};

/// Delegation URLs found unusable, each logged once.
static BAD_DELEGATIONS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Follows each configured host's verified index (D0058): its `label` filters not
/// subscribed yet are added, up to `MYRIAD_MAX_FILTERS` filters in all, unless excluded; a name
/// another host's filter holds already gets a local name (`local_name`); a followed label its
/// host's index no longer names as a label is dropped once its release has expired, an
/// excluded one at once. A host without a verified index changes nothing. Block, favor and
/// disfavor filters are never followed (D0058).
pub fn follow_hosts(engine: &Engine) {
    let config = &engine.config;
    let indexes = engine.indexes.lock().unwrap().clone();
    // The users' filters' names stay theirs; a followed filter never takes one.
    let user_names: Vec<String> = {
        let held = engine.user_filters.read().unwrap();
        held.iter().map(|f| f.name.clone()).collect()
    };
    let users: Vec<&str> = user_names.iter().map(String::as_str).collect();
    let mut subscribed = engine.filters.write().unwrap();
    let dropped = drop_retired(config, &mut subscribed, &indexes);
    let followed = follow_new(config, &mut subscribed, &users, &indexes);
    if dropped || followed {
        save_followed(config, &subscribed);
    }
}

/// Block subscriptions follow the root's delegation of their filter (D0061): with one in
/// force, the filter is fetched from a holder's service and taken only when signed by that
/// holder's key, and its tags go there; a configured subscription of that name from another
/// host or key is superseded. The holder followed keeps its rank in a new order; any other
/// subscription follows holder 1 (`filters::failover` moves along the order). A held release
/// signed by a key the delegation marks compromised is dropped at once (decision 12). Queued
/// tags for another holder of the order go to the one followed. Without a delegation nothing
/// changes.
pub fn apply_delegations(engine: &Engine) {
    let delegations = community::delegations(engine);
    if delegations.is_empty() {
        return;
    }
    let mut retargets = Vec::new();
    let mut subscribed = engine.filters.write().unwrap();
    for f in subscribed
        .iter_mut()
        .filter(|f| f.subscription.tier == Tier::Block)
    {
        let Some(delegation) = common::community::holder(&delegations, &f.subscription.filter)
        else {
            continue;
        };
        drop_compromised(f, delegation);
        let holders = delegation.holders();
        drop_outside_order(f, &holders);
        // No answer noted yet: just started, so the holder followed before the restart, if the
        // order still names it, and its silence so far.
        let kept = (f.answers == Answers::default())
            .then(|| kept_holder(&engine.config, &f.name))
            .flatten()
            .filter(|kept| delegation.rank(&kept.key).is_some());
        let rank = kept
            .as_ref()
            .and_then(|kept| delegation.rank(&kept.key))
            .or_else(|| delegation.rank(&signing::encode_key(&f.subscription.key)))
            .unwrap_or(0);
        let (key, url) = holders[rank];
        if !follow_holder(engine, f, key, url) {
            continue;
        }
        if let Some(kept) = kept.filter(|kept| kept.url == f.subscription.url) {
            f.answers.silent_since = kept.silent_since;
        }
        keep_from_order(&engine.config, f, &holders);
        retargets.push(Retarget {
            name: f.name.clone(),
            host_filter: f.subscription.filter.clone(),
            url: f.subscription.url.clone(),
            key: key.to_owned(),
            maintainer: local::maintainer(&f.subscription),
        });
    }
    // The local state's lock is never taken under the filters' lock.
    drop(subscribed);
    retarget_queued(engine, &retargets);
}

/// Where queued tags for a block filter's other holders go now (D0061).
struct Retarget {
    /// The filter's local name, as queued tags carry it, and the host's name for it, which every
    /// holder's URL for the filter ends in.
    name: String,
    host_filter: String,
    url: String,
    key: String,
    /// The followed holder's origin, as consents name it.
    maintainer: String,
}

impl Retarget {
    /// Whether `queued` is a tag of this filter recorded for a URL of the filter other than the
    /// holder's now. A tag without a URL is found by name and needs no move.
    fn is_stale(&self, queued: &local::Queued) -> bool {
        let recorded = queued.url.as_deref().filter(|url| *url != self.url);
        queued.tag.filter == self.name
            && recorded
                .and_then(|url| reqwest::Url::parse(url).ok())
                .and_then(|url| url.path_segments()?.next_back().map(str::to_owned))
                .is_some_and(|name| name == self.host_filter)
    }
}

/// Points every queued tag of a retarget's filter recorded for another URL of the filter
/// (another holder, of any earlier order) at its holder. A tag waiting to be sent keeps waiting
/// only when its caller consented to that holder; else it waits for the caller's next
/// submission, which asks consent first (D0007). Memory only until the next write of
/// `local.json`; repeated at every poll, so a restart loses nothing.
fn retarget_queued(engine: &Engine, retargets: &[Retarget]) {
    if retargets.is_empty() {
        return;
    }
    let mut moved = 0;
    let mut local = engine.local.lock().unwrap();
    for queue in local.queues.values_mut() {
        for queued in queue.tags.iter_mut() {
            let Some(to) = retargets.iter().find(|r| r.is_stale(queued)) else {
                continue;
            };
            queued.url = Some(to.url.clone());
            queued.key = Some(to.key.clone());
            if !queue.consented.contains(&to.maintainer) {
                queued.send_at = None;
            }
            moved += 1;
        }
    }
    if moved > 0 {
        tracing::info!("{moved} queued tags now go to the block-filter holder followed");
    }
}

/// Without a held release, takes the kept one if a holder of the order signed it: after a
/// restart the subscription starts at holder 1 again, while the release kept on disk may be a
/// later holder's, taken after a move. It stays in use until the followed holder answers.
fn keep_from_order(config: &Config, f: &mut Subscribed, holders: &[(&str, &str)]) {
    if f.release.is_some() {
        return;
    }
    let dir = release_dir(config, &f.name);
    for (key, _) in holders {
        let Some(key) = signing::decode_key(key) else {
            continue;
        };
        // A file another holder signed fails this key's check; that is expected here.
        if let Ok(Some(release)) = subscription::load(&dir, &key, Tier::Block, config.label_cap) {
            f.inherited = key != f.subscription.key;
            f.release = Some(Arc::new(release));
            return;
        }
    }
}

/// Just after a start, drops the release read from disk when no holder of the order signed it:
/// it was loaded with the key `holder.json` names, before the order was known. A release kept
/// past a handover is left alone.
fn drop_outside_order(f: &mut Subscribed, holders: &[(&str, &str)]) {
    let Some(release) = f.release.as_ref().filter(|_| !f.inherited) else {
        return;
    };
    if f.answers != Answers::default() {
        return;
    }
    let manifest = release.bloom.manifest().signed_bytes();
    let signed_by_holder = holders
        .iter()
        .any(|(key, _)| signing::verify(key, &manifest, &release.signature));
    if !signed_by_holder {
        tracing::warn!(
            "filter {}: the kept release is signed by no holder of the order; dropped",
            f.name
        );
        f.release = None;
    }
}

/// Drops `f`'s held release when one of the keys `delegation` marks compromised signed it.
fn drop_compromised(f: &mut Subscribed, delegation: &Delegation) {
    let Some(release) = &f.release else {
        return;
    };
    let manifest = release.bloom.manifest().signed_bytes();
    let signed_by_compromised = delegation
        .compromised
        .iter()
        .any(|key| signing::verify(key, &manifest, &release.signature));
    if signed_by_compromised {
        tracing::warn!(
            "filter {}: the held release is signed by a key the root marked compromised; dropped",
            f.name
        );
        f.release = None;
        f.inherited = false;
    }
}

/// Points `f` at the holder with `key` whose filters service is at `holder_url`, unless it is
/// there already; false when the key or URL is unusable.
pub(super) fn follow_holder(
    engine: &Engine,
    f: &mut Subscribed,
    key: &str,
    holder_url: &str,
) -> bool {
    let Some(decoded) = signing::decode_key(key) else {
        tracing::warn!("filter {}: delegated to an invalid key; ignored", f.name);
        return false;
    };
    let url = format!(
        "{}/filters/{}",
        holder_url.trim_end_matches('/'),
        f.subscription.filter
    );
    if reqwest::Url::parse(&url).is_err() {
        if BAD_DELEGATIONS.lock().unwrap().insert(url.clone()) {
            tracing::warn!(
                "filter {}: delegated to {url:?}, not a URL; ignored",
                f.name
            );
        }
        return false;
    }
    if f.subscription.url == url && f.subscription.key == decoded {
        return true;
    }
    tracing::info!(
        "filter {}: delegated to {key} at {holder_url}; the subscription to {} is superseded",
        f.name,
        f.subscription.url
    );
    f.subscription = Subscription {
        url,
        key: decoded,
        ..f.subscription.clone()
    };
    f.answers = Answers::default();
    // The new holder's release kept on disk, if any; else the former holder's stays in use
    // until the new holder answers, even past its expiry: a holder that is
    // down must not leave the filter without a release.
    // Only the new holder's own release; a file another holder signed is expected here.
    match kept_release_signed_by(&engine.config, &f.name, key) {
        Some(release) => {
            f.release = Some(release);
            f.inherited = false;
        }
        None => f.inherited = f.release.is_some(),
    }
    true
}

/// Drops the followed labels that are excluded, and those their host's index no longer names
/// as a label once their release has expired (D0058). True when any went.
fn drop_retired(
    config: &Config,
    subscribed: &mut Vec<Subscribed>,
    indexes: &HashMap<String, FilterIndex>,
) -> bool {
    let now = unix_now();
    let before = subscribed.len();
    subscribed.retain(|f| {
        if !f.from_host {
            return true;
        }
        if excluded(config, &f.subscription) {
            return false;
        }
        let key = signing::encode_key(&f.subscription.key);
        let Some(index) = indexes.get(&key) else {
            return true;
        };
        let named = index
            .filters
            .iter()
            .any(|i| i.name == f.subscription.filter && i.tier == Tier::Label);
        // Served until its last release expires (D0058).
        named
            || f.release
                .as_ref()
                .is_some_and(|r| r.bloom.manifest().expires_at > now)
    });
    let dropped = before - subscribed.len();
    if dropped > 0 {
        tracing::info!("dropped {dropped} filters their hosts no longer name");
    }
    dropped > 0
}

/// Adds the `label` filters the configured hosts' indexes name and `subscribed` lacks, up to
/// `MYRIAD_MAX_FILTERS`. True when any was added.
fn follow_new(
    config: &Config,
    subscribed: &mut Vec<Subscribed>,
    users: &[&str],
    indexes: &HashMap<String, FilterIndex>,
) -> bool {
    let mut hosts: Vec<(String, String)> = Vec::new();
    for s in &config.subscriptions {
        let host = (local::maintainer(s), signing::encode_key(&s.key));
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    let mut added = false;
    for (origin, key) in hosts {
        let Some(index) = indexes.get(&key) else {
            continue;
        };
        for info in index.filters.iter().filter(|i| i.tier == Tier::Label) {
            let entry = format!("{origin}/filters/{} {key} label", info.name);
            // A name the URL cannot carry is skipped, as a configured entry would be refused.
            let Ok(mut parsed) = subscription::parse_subscriptions(&entry) else {
                continue;
            };
            let Some(s) = parsed.pop().filter(|s| s.filter == info.name) else {
                continue;
            };
            if subscribed.iter().any(|f| f.subscription.url == s.url) || excluded(config, &s) {
                continue;
            }
            let what = format!("label {} of {origin}", info.name);
            if subscribed.len() >= config.max_filters {
                // Every index poll meets the limit again.
                common::outage_failed_now!(
                    &s.url,
                    what,
                    format!(
                        "not followed: MYRIAD_MAX_FILTERS ({}) reached",
                        config.max_filters
                    )
                );
                continue;
            }
            common::outage_recovered!(&s.url, what);
            tracing::info!("filter {}: followed from {origin}", s.filter);
            added |= add(config, subscribed, users, s, true);
        }
    }
    added
}

/// Keeps the followed labels in `followed-filters.json`, so a restart has them before the next
/// index poll.
fn save_followed(config: &Config, subscribed: &[Subscribed]) {
    let entries: Vec<String> = subscribed
        .iter()
        .filter(|f| f.from_host)
        .map(|f| {
            let key = signing::encode_key(&f.subscription.key);
            format!("{} {key} label", f.subscription.url)
        })
        .collect();
    let path = config.data_dir.join(format!("{FOLLOWED}.json"));
    let json = serde_json::to_vec_pretty(&entries).expect("strings serialize");
    // Kept in memory even if saving fails; the next poll follows the index again.
    if let Err(err) = store::write(&path, &json) {
        tracing::error!("{err}");
    }
}
