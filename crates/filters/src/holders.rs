//! A block filter's holders after the first (D0061): every holder in the root's order takes the
//! filter's tags, but only the first one not silent for `MYRIAD_HOLDER_SILENCE_SECS` releases it.
//! A holder at rank 2 or later asks the holders before it for the filter's manifest every
//! `MYRIAD_ROOT_POLL_SECS`; an answer counts only when it is signed by that holder's key, so a
//! stranger at its address cannot hold this one back.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use common::community::holder_answers;

use crate::state::Filters;

/// Per `(filter, holder key)` of an earlier holder: the first unanswered ask since its last
/// answer, `None` while it answers. A holder not asked yet has no entry and counts as answering,
/// so a restart never releases before the silence has passed again.
pub type Silences = HashMap<(String, String), Option<u64>>;

/// The `(key, url)` of the holders before this host in block filter `filter`'s order; `None` when
/// no delegation is in force or it does not name this host.
pub fn earlier(filters: &Filters, filter: &str) -> Option<Vec<(String, String)>> {
    let revoked = filters.revoked.read().unwrap();
    let delegation = revoked.delegation(filter)?;
    let rank = delegation.rank(&filters.public_key)?;
    Some(
        delegation.holders()[..rank]
            .iter()
            .map(|(key, url)| (key.to_string(), url.to_string()))
            .collect(),
    )
}

/// The block filters this host is a later holder of and must not release now: a holder before it
/// answered within the silence (or was not asked yet).
pub fn waiting(filters: &Filters) -> HashSet<String> {
    let names: Vec<String> = {
        let state = filters.state.lock().unwrap();
        state.iter().map(|filter| filter.name.clone()).collect()
    };
    let silences = filters.silences.lock().unwrap();
    let (now, silence) = (filters.now(), filters.config.holder_silence.as_secs());
    names
        .into_iter()
        .filter(|name| {
            let Some(before) = earlier(filters, name) else {
                return false;
            };
            let mut since: Vec<Option<u64>> = before
                .iter()
                .map(|(key, _)| {
                    silences
                        .get(&(name.clone(), key.clone()))
                        .copied()
                        .flatten()
                })
                .collect();
            // This host itself, which always answers.
            since.push(None);
            common::community::acting_rank(&since, now, silence) != Some(before.len())
        })
        .collect()
}

/// Asks every earlier holder of the filters this host holds later at once, then every
/// `MYRIAD_ROOT_POLL_SECS`, for ever.
pub async fn watch(filters: Arc<Filters>) {
    let http = common::client::internal(Duration::from_secs(10));
    loop {
        ask(&filters, &http).await;
        tokio::time::sleep(filters.config.root_poll).await;
    }
}

/// One round: each earlier holder of each filter this host holds later is asked for that filter's
/// manifest, and its silence noted.
pub async fn ask(filters: &Filters, http: &reqwest::Client) {
    let names: Vec<String> = {
        let state = filters.state.lock().unwrap();
        state.iter().map(|filter| filter.name.clone()).collect()
    };
    for name in names {
        let Some(before) = earlier(filters, &name) else {
            continue;
        };
        for (key, url) in before {
            let answered = holder_answers(http, &url, &name, &key, filters.now())
                .await
                .is_some();
            let now = filters.now();
            let mut silences = filters.silences.lock().unwrap();
            let entry = silences.entry((name.clone(), key.clone())).or_default();
            match (answered, *entry) {
                (true, _) => *entry = None,
                (false, None) => {
                    // The key only: this service logs no addresses.
                    tracing::warn!("filter {name}: holder {key} is silent");
                    *entry = Some(now);
                }
                (false, Some(_)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests;
