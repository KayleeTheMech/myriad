//! The subscribed filters the engine holds, their local names and their kept releases.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use common::subscription::{self, Subscription, VerifiedRelease};
use common::{Tier, signing, store};

use crate::config::Config;
use crate::datadir;

/// `followed-filters.json`: the labels followed from hosts, as `MYRIAD_SUBSCRIPTIONS` entries,
/// so a restart keeps them until the next index poll.
pub(super) const FOLLOWED: &str = "followed-filters";
/// `filter-names.json`: the local names given to followed and users' filters, by filter URL, so
/// a restart gives each the same name again and a held tag keeps meaning the same filter.
const NAMES: &str = "filter-names";

/// One subscribed filter as the engine holds it.
pub struct Subscribed {
    /// As configured or followed; `subscription.filter` is the host's name for it.
    pub subscription: Subscription,
    /// The name this node knows it by: the host's name, or for a second host's filter of a name
    /// already subscribed `<name>@<first 8 characters of the host key>` (D0056).
    pub name: String,
    /// The newest verified release.
    pub release: Option<Arc<VerifiedRelease>>,
    /// Followed from its host's index (D0058), not configured.
    pub from_host: bool,
    /// How its host answered the polls since this engine started.
    pub answers: Answers,
    /// `release` is the former holder's, kept past a handover until the new holder's first
    /// release: any verified release of the new holder replaces it, whatever its
    /// version, since a holder that never imported the filter's record starts lower.
    pub inherited: bool,
}

impl Subscribed {
    /// Its subscription as this node names it: `filter` is the local name. The host's name and
    /// the release check need [`Subscribed::subscription`].
    pub fn named(&self) -> Subscription {
        Subscription {
            filter: self.name.clone(),
            ..self.subscription.clone()
        }
    }
}

/// When a filter's host last answered a poll, and since when it has not. A host
/// answers when it serves a manifest, even one refused; a transport error or a non-2xx status
/// is silence.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Answers {
    pub last: Option<u64>,
    /// The first silent poll after the last answer; `None` while it answers.
    pub silent_since: Option<u64>,
}

impl Answers {
    pub(super) fn note(&mut self, answered: bool, now: u64) {
        if answered {
            *self = Answers {
                last: Some(now),
                silent_since: None,
            };
        } else {
            self.silent_since.get_or_insert(now);
        }
    }
}

/// The configured subscriptions in their order (the first of a name keeps it), then the
/// followed ones kept from before, each with its kept release. A followed URL that is
/// configured now, or excluded, is left out.
pub fn load(config: &Config) -> Result<Vec<Subscribed>, String> {
    let entries: Vec<String> = datadir::load(&config.data_dir, FOLLOWED)?;
    let followed = subscription::parse_subscriptions(&entries.join(","))
        .map_err(|err| format!("{FOLLOWED}.json: {err}"))?;
    let mut subscribed: Vec<Subscribed> = Vec::new();
    for s in &config.subscriptions {
        add(config, &mut subscribed, &[], s.clone(), false);
    }
    for s in followed {
        let taken = subscribed.iter().any(|f| f.subscription.url == s.url);
        if !taken && !excluded(config, &s) {
            add(config, &mut subscribed, &[], s, true);
        }
    }
    Ok(subscribed)
}

/// The name a new subscription gets, none of `taken`: the name it had before if kept
/// (`filter-names.json`) and free, else the host's name if free, else the name with the first 8
/// characters of the host key, else with all of it. Keys are base64url, so the name stays a URL
/// path segment. `None` when all are taken.
pub fn local_name(
    taken: &[&str],
    subscription: &Subscription,
    kept: Option<&str>,
) -> Option<String> {
    let free = |name: &str| !name.is_empty() && !taken.contains(&name);
    let key = signing::encode_key(&subscription.key);
    let short = format!("{}@{}", subscription.filter, &key[..8]);
    let long = format!("{}@{key}", subscription.filter);
    let kept = kept.map(str::to_owned);
    kept.into_iter()
        .chain([subscription.filter.clone(), short, long])
        .find(|name| free(name))
}

pub fn kept_names(config: &Config) -> BTreeMap<String, String> {
    datadir::load(&config.data_dir, NAMES).unwrap_or_else(|err| {
        tracing::error!("{err}");
        BTreeMap::new()
    })
}

pub fn keep_name(config: &Config, url: &str, name: &str) {
    let kept = datadir::update(
        &config.data_dir,
        NAMES,
        |names: &mut BTreeMap<String, String>| {
            (names.get(url).map(String::as_str) != Some(name))
                .then(|| names.insert(url.to_owned(), name.to_owned()))
                .map(|_| ())
        },
    );
    if let Err(err) = kept {
        tracing::error!("{err}");
    }
}

/// The kept release of a subscription, so a restart keeps its filters. One that fails its
/// checks is left out and fetched again.
pub fn kept_release(
    config: &Config,
    subscription: &Subscription,
    name: &str,
) -> Option<Arc<VerifiedRelease>> {
    let dir = release_dir(config, name);
    match subscription::load(&dir, &subscription.key, subscription.tier, config.label_cap) {
        Ok(release) => release.map(Arc::new),
        Err(err) => {
            tracing::warn!("filter {name}: kept release refused: {err}");
            None
        }
    }
}

/// A block filter's kept release if `key` signed it; none, without a warning, when another key
/// did: its file is the holder's it was taken from, which is not always the one named by the
/// subscription.
pub(super) fn kept_release_signed_by(
    config: &Config,
    name: &str,
    key: &str,
) -> Option<Arc<VerifiedRelease>> {
    let key = signing::decode_key(key)?;
    let dir = release_dir(config, name);
    match subscription::load(&dir, &key, Tier::Block, config.label_cap) {
        Ok(release) => release.map(Arc::new),
        Err(err) => {
            tracing::debug!("filter {name}: kept release not taken: {err}");
            None
        }
    }
}

pub(super) fn release_dir(config: &Config, name: &str) -> PathBuf {
    config.data_dir.join("releases").join(name)
}

/// `holder.json` beside a block filter's kept release (D0061): the holder of its order followed
/// and since when it is silent, so a restart neither starts at holder 1 again nor restarts the
/// wait for the next one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct KeptHolder {
    /// The holder's key, wire form.
    pub key: String,
    /// The subscription URL followed, `<holder url>/filters/<filter>`.
    pub url: String,
    pub silent_since: Option<u64>,
    /// The highest version taken from each holder, by key: a release of a holder returned to
    /// is refused below it, so an old one of its own cannot be replayed (D0061).
    #[serde(default)]
    pub floors: BTreeMap<String, u64>,
}

pub(super) fn kept_holder(config: &Config, name: &str) -> Option<KeptHolder> {
    store::read_json(&release_dir(config, name).join("holder.json"))
        .ok()
        .flatten()
}

/// Writes `holder`, its floors raised to the kept ones, unless that is what is kept already.
pub(super) fn keep_holder(config: &Config, name: &str, holder: &KeptHolder) {
    let kept = kept_holder(config, name);
    let mut holder = holder.clone();
    for (key, version) in kept.iter().flat_map(|kept| &kept.floors) {
        let floor = holder.floors.entry(key.clone()).or_default();
        *floor = (*floor).max(*version);
    }
    if kept.as_ref() == Some(&holder) {
        return;
    }
    let dir = release_dir(config, name);
    let json = serde_json::to_vec(&holder).expect("strings and numbers serialise");
    let written = std::fs::create_dir_all(&dir)
        .map_err(|err| format!("{}: {err}", dir.display()))
        .and_then(|()| store::write(&dir.join("holder.json"), &json));
    // Kept in memory even if saving fails; a restart then starts at holder 1.
    if let Err(err) = written {
        tracing::error!("filter {name}: keeping the holder followed failed: {err}");
    }
}

/// Adds `subscription` to `subscribed` under a local name that neither `subscribed` nor
/// `others` (the users' filters) holds, with its kept release; a followed filter's name is kept
/// across restarts. False when no name is free.
pub(super) fn add(
    config: &Config,
    subscribed: &mut Vec<Subscribed>,
    others: &[&str],
    subscription: Subscription,
    from_host: bool,
) -> bool {
    let mut taken: Vec<&str> = subscribed.iter().map(|f| f.name.as_str()).collect();
    taken.extend_from_slice(others);
    let kept = from_host
        .then(|| kept_names(config).get(&subscription.url).cloned())
        .flatten();
    let Some(name) = local_name(&taken, &subscription, kept.as_deref()) else {
        tracing::warn!(
            "filter {}: no free local name; not subscribed",
            subscription.url
        );
        return false;
    };
    if from_host {
        keep_name(config, &subscription.url, &name);
    }
    // A block filter's file is the holder followed's, which `holder.json` names; the first poll
    // checks that key against the order in force.
    let holder = (subscription.tier == Tier::Block)
        .then(|| kept_holder(config, &name))
        .flatten();
    let release = match holder {
        Some(holder) => kept_release_signed_by(config, &name, &holder.key),
        None => kept_release(config, &subscription, &name),
    };
    subscribed.push(Subscribed {
        release,
        subscription,
        name,
        from_host,
        answers: Answers::default(),
        inherited: false,
    });
    true
}

/// Whether `MYRIAD_EXCLUDED_LABELS` names the filter, by name or as `<host key>/<name>`.
pub(super) fn excluded(config: &Config, subscription: &Subscription) -> bool {
    let key = signing::encode_key(&subscription.key);
    let qualified = format!("{key}/{}", subscription.filter);
    config
        .excluded_labels
        .iter()
        .any(|entry| *entry == subscription.filter || *entry == qualified)
}
