//! Moving along a block filter's order of holders (D0061): a subscriber follows the next holder
//! that answers once the one it follows has been silent for `MYRIAD_HOLDER_SILENCE_SECS`, and
//! goes back to an earlier holder as soon as that one answers again (a split healed). A holder
//! answers when it serves a manifest of the filter signed by its key
//! ([`common::community::holder_answers`]).

use std::collections::BTreeMap;

use common::community::holder_answers;
use common::{Tier, signing};

use super::follow::follow_holder;
use super::subscriptions::{KeptHolder, keep_holder, kept_holder};
use crate::community;
use crate::peers::unix_now;
use crate::state::Engine;

/// One block subscription with an order of more than one holder, as read before asking.
struct Followed {
    name: String,
    url: String,
    filter: String,
    rank: usize,
    holders: Vec<(String, String)>,
    silent_since: Option<u64>,
}

/// Runs after each subscription poll. With the followed holder answering and first in the
/// order, it asks nobody.
pub async fn failover(engine: &Engine, http: &reqwest::Client) {
    let delegations = community::delegations(engine);
    if delegations.is_empty() {
        return;
    }
    let followed: Vec<Followed> = {
        let subscribed = engine.filters.read().unwrap();
        subscribed
            .iter()
            .filter(|s| s.subscription.tier == Tier::Block)
            .filter_map(|s| {
                let delegation = common::community::holder(&delegations, &s.subscription.filter)?;
                let holders = delegation.holders();
                let rank = delegation.rank(&signing::encode_key(&s.subscription.key))?;
                (holders.len() > 1).then(|| Followed {
                    name: s.name.clone(),
                    url: s.subscription.url.clone(),
                    filter: s.subscription.filter.clone(),
                    rank,
                    holders: holders
                        .iter()
                        .map(|(key, url)| (key.to_string(), url.to_string()))
                        .collect(),
                    silent_since: s.answers.silent_since,
                })
            })
            .collect()
    };
    let silence = engine.config.holder_silence.as_secs();
    for f in followed {
        let floors = kept_holder(&engine.config, &f.name)
            .map(|kept| kept.floors)
            .unwrap_or_default();
        let target = target(http, &f, &floors, unix_now(), silence).await;
        let kept = {
            let mut subscribed = engine.filters.write().unwrap();
            let Some(s) = subscribed.iter_mut().find(|s| s.subscription.url == f.url) else {
                continue;
            };
            if let Some(target) = target {
                let (key, holder_url) = &f.holders[target];
                if follow_holder(engine, s, key, holder_url) {
                    tracing::warn!(
                        "filter {}: now follows holder {} of {} at {holder_url}",
                        s.name,
                        target + 1,
                        f.holders.len()
                    );
                }
            }
            let holder = KeptHolder {
                key: signing::encode_key(&s.subscription.key),
                url: s.subscription.url.clone(),
                silent_since: s.answers.silent_since,
                floors: Default::default(),
            };
            (s.name.clone(), holder)
        };
        keep_holder(&engine.config, &kept.0, &kept.1);
    }
}

/// Moves every held silence, in memory and in `holder.json`, `secs` into the past: a test lets
/// the silence pass without waiting for it.
#[cfg(test)]
pub fn age_silence(engine: &Engine, secs: u64) {
    let mut subscribed = engine.filters.write().unwrap();
    for s in subscribed.iter_mut() {
        let Some(since) = s.answers.silent_since.as_mut() else {
            continue;
        };
        *since -= secs;
        let kept = kept_holder(&engine.config, &s.name);
        let holder = KeptHolder {
            key: signing::encode_key(&s.subscription.key),
            url: s.subscription.url.clone(),
            silent_since: Some(*since),
            floors: kept.map(|kept| kept.floors).unwrap_or_default(),
        };
        keep_holder(&engine.config, &s.name, &holder);
    }
}

/// The rank to follow instead of `f.rank`: the first earlier holder that answers with a version
/// not below its floor (the highest taken from it; lower is a replay), else, once the followed
/// one is silent for `silence` seconds, the first later one that answers.
async fn target(
    http: &reqwest::Client,
    f: &Followed,
    floors: &BTreeMap<String, u64>,
    now: u64,
    silence: u64,
) -> Option<usize> {
    for (rank, (key, url)) in f.holders[..f.rank].iter().enumerate() {
        let version = holder_answers(http, url, &f.filter, key, now).await;
        if version.is_some_and(|version| floors.get(key).is_none_or(|floor| version >= *floor)) {
            return Some(rank);
        }
    }
    let silent = f
        .silent_since
        .is_some_and(|since| now.saturating_sub(since) >= silence);
    if !silent {
        return None;
    }
    for (rank, (key, url)) in f.holders.iter().enumerate().skip(f.rank + 1) {
        if holder_answers(http, url, &f.filter, key, now)
            .await
            .is_some()
        {
            return Some(rank);
        }
    }
    None
}
