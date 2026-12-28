//! The community root (D0073): the root's revocation list, taken from this service's own node's
//! engine (D0074 serves it to certified nodes only, and the filters service is not a node), verified
//! against `MYRIAD_ROOT`'s key and kept as the union of every list taken, in
//! `$MYRIAD_DATA_DIR/revocations.json`; the block-filter delegations of the newest list (by its
//! signed `version`) in `delegations.json`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use common::store::read_json;
use common::{CertificateRole, Delegation, Revocation, RevocationList, signing};

use crate::evidence;
use crate::state::{Filters, reclassify};

/// Largest revocation list taken, about 40,000 entries.
const MAX_LIST_BYTES: u64 = 4 * 1024 * 1024;

/// The revoked keys and block-filter delegations taken so far.
#[derive(Default)]
pub struct Revoked {
    /// `revocations.json`.
    path: PathBuf,
    /// In the order taken; written as they are.
    entries: Vec<Revocation>,
    nodes: HashSet<String>,
    /// Tagger keys as `signing::key_hash`.
    taggers: HashSet<String>,
    /// `delegations.json`: the delegations of the newest list taken (D0061).
    delegations_path: PathBuf,
    delegations: HeldDelegations,
}

/// The delegations of the root's list with the highest version taken: a replayed older list,
/// even one of the same day, cannot revert a handover (security review C5).
#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct HeldDelegations {
    /// The list's `version`; `None` before the first, or as saved before versions existed.
    #[serde(default)]
    version: Option<u64>,
    delegations: Vec<Delegation>,
}

/// `delegations.json` as written now, or as a bare array before lists were versioned.
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum SavedDelegations {
    Held(HeldDelegations),
    Unversioned(Vec<Delegation>),
}

impl Default for SavedDelegations {
    fn default() -> Self {
        SavedDelegations::Held(HeldDelegations::default())
    }
}

impl Revoked {
    /// The keys and delegations saved in `data_dir`; none when the files are missing.
    pub fn load(data_dir: &Path) -> Result<Revoked, String> {
        let path = data_dir.join("revocations.json");
        let delegations_path = data_dir.join("delegations.json");
        let entries: Vec<Revocation> = read_json(&path)?.unwrap_or_default();
        let delegations = match read_json(&delegations_path)?.unwrap_or_default() {
            SavedDelegations::Held(held) => held,
            SavedDelegations::Unversioned(delegations) => HeldDelegations {
                version: None,
                delegations,
            },
        };
        let mut revoked = Revoked {
            path,
            delegations,
            delegations_path,
            ..Revoked::default()
        };
        revoked.add(entries);
        Ok(revoked)
    }

    /// Takes the delegations of a root's list of `version` if it is newer than the one held,
    /// and saves them; whether the delegations changed. An older or equal version is ignored.
    fn delegate(&mut self, version: u64, delegations: Vec<Delegation>) -> Result<bool, String> {
        if self.delegations.version.is_some_and(|held| version <= held) {
            tracing::debug!(
                version,
                "a revocation list not newer than the one held: delegations kept"
            );
            return Ok(false);
        }
        let changed = self.delegations.delegations != delegations;
        self.delegations = HeldDelegations {
            version: Some(version),
            delegations,
        };
        let json = serde_json::to_vec(&self.delegations).expect("strings and numbers only");
        common::store::write(&self.delegations_path, &json)?;
        Ok(changed)
    }

    /// The filters whose delegation in force does not name `own` (wire form) at any rank.
    pub fn delegated_away(&self, own: &str) -> HashSet<String> {
        self.delegations
            .delegations
            .iter()
            .map(|delegation| delegation.filter.as_str())
            .filter(|filter| {
                self.delegation(filter)
                    .is_some_and(|d| d.rank(own).is_none())
            })
            .map(str::to_owned)
            .collect()
    }

    /// The delegation in force for block filter `filter`, if any.
    pub fn delegation(&self, filter: &str) -> Option<&Delegation> {
        common::community::holder(&self.delegations.delegations, filter)
    }

    /// Adds the entries not held yet; whether there were any.
    fn add(&mut self, entries: Vec<Revocation>) -> bool {
        let before = self.entries.len();
        for entry in entries {
            let new = match entry.role {
                CertificateRole::Node => self.nodes.insert(entry.key.clone()),
                CertificateRole::Tagger => self.taggers.insert(entry.key.clone()),
            };
            if new {
                self.entries.push(entry);
            }
        }
        self.entries.len() > before
    }

    pub fn node(&self, key: &str) -> bool {
        self.nodes.contains(key)
    }

    /// `key` in wire form.
    pub fn tagger(&self, key: &str) -> bool {
        self.taggers.contains(&signing::key_hash(key))
    }
}

/// Takes `list` if the configured root signed it: adds its keys to the union and, if it is newer
/// than the list held, takes its delegations; saves both and, when keys were added, turns the
/// pending votes they no longer allow into reports. Whether keys were added.
pub fn take(filters: &Filters, list: RevocationList) -> Result<bool, String> {
    let Some(root) = &filters.config.root else {
        return Ok(false);
    };
    if !signing::verify_revocations(&list, &root.key) {
        return Err("revocation list not signed by the root".into());
    }
    let mut revoked = filters.revoked.write().unwrap();
    if revoked.delegate(list.version, list.delegations)? {
        tracing::info!("block-filter delegations taken");
    }
    if !revoked.add(list.revoked) {
        return Ok(false);
    }
    let json = serde_json::to_vec(&revoked.entries).expect("strings and enums only");
    common::store::write(&revoked.path, &json)?;
    let mut state = filters.state.lock().unwrap();
    for filter in state.iter_mut() {
        let before = filter
            .pending
            .values()
            .map(|tally| tally.len())
            .sum::<usize>();
        reclassify(filter, &filters.config, &revoked);
        if filter
            .pending
            .values()
            .map(|tally| tally.len())
            .sum::<usize>()
            != before
        {
            filter.dirty = true;
        }
    }
    Ok(true)
}

/// Node keys the maintainer pinned as accepted issuers (a `high` entry of `MYRIAD_PEERS`, or
/// `MYRIAD_MAINTAINER_NODE_KEY`) that the root revoked, sorted. The revocation wins (answer
/// 2.10): their votes are refused, so the dashboard asks to take them out of the configuration.
pub fn revoked_pins(filters: &Filters) -> Vec<String> {
    let revoked = filters.revoked.read().unwrap();
    let mut keys: Vec<String> = filters
        .config
        .accepted_issuers
        .iter()
        .filter(|key| revoked.node(key))
        .cloned()
        .collect();
    keys.sort();
    keys
}

/// `GET /community/revoked-pins` on the maintainer port: [`revoked_pins`] as a JSON array.
pub async fn revoked_pins_route(
    axum::extract::State(filters): axum::extract::State<Arc<Filters>>,
) -> axum::Json<Vec<String>> {
    axum::Json(revoked_pins(&filters))
}

/// Polls `MYRIAD_REVOCATIONS_URL` at once and then every `MYRIAD_ROOT_POLL_SECS`, for ever. A
/// failed poll keeps what was taken (choice D: the list only grows, and certificates expire).
pub async fn follow(filters: Arc<Filters>) {
    let Some(url) = filters.config.revocations_url.clone() else {
        return;
    };
    let http = common::client::internal(std::time::Duration::from_secs(10));
    loop {
        match poll(&http, &url).await {
            Ok(Some(list)) => match take(&filters, list) {
                Ok(true) => tracing::info!("revocation list taken, new keys revoked"),
                Ok(false) => {}
                Err(err) => tracing::warn!("revocation list ignored: {err}"),
            },
            Ok(None) => {}
            Err(err) => tracing::warn!("revocation list poll failed: {err}"),
        }
        tokio::time::sleep(filters.config.root_poll).await;
    }
}

/// The engine's list; `None` while it holds none (404).
async fn poll(http: &reqwest::Client, url: &str) -> Result<Option<RevocationList>, String> {
    let response = http
        .get(url)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    evidence::read_json(response, MAX_LIST_BYTES)
        .await
        .map(Some)
}

#[cfg(test)]
mod tests;
