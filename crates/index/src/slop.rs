//! The slop counts by host, the index's record of them (D0043): the crawler sends the
//! counts of the hosts it touched, the index keeps them in `slop-counts.json` beside the indexes
//! and derives each host's share for the adjacency penalty (D0043).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use tantivy::Score;

use common::SlopCount;
use common::store::read_json;

use crate::blocking::ended;
use crate::ranking::Ranking;

/// Most hosts the counts hold, about 6 MB of JSON at 30-byte host names. Counts of hosts no
/// crawler names again are kept, so without a bound the map would only grow.
pub const SLOP_HOSTS: usize = 100_000;

pub struct SlopCounts {
    /// `slop-counts.json` in the data directory.
    path: PathBuf,
    /// By host, lowercase and without port; no host has both counts 0. Held while the file is
    /// written, so the file follows the order of the updates.
    counts: Mutex<BTreeMap<String, SlopCount>>,
    ranking: Arc<Ranking>,
}

impl SlopCounts {
    /// The counts saved in `data_dir`, applied to `ranking` at once; none when the file is
    /// missing. An unreadable or invalid file is an error naming it.
    pub fn load(data_dir: &Path, ranking: Arc<Ranking>) -> Result<SlopCounts, String> {
        let path = data_dir.join("slop-counts.json");
        let counts: BTreeMap<String, SlopCount> = read_json(&path)?.unwrap_or_default();
        ranking.set_slop_shares(shares(&counts));
        Ok(SlopCounts {
            path,
            counts: Mutex::new(counts),
            ranking,
        })
    }

    /// Takes a crawler's counts: a named host gets them, a host with both counts 0 is removed,
    /// and hosts left out keep theirs. Beyond [`SLOP_HOSTS`] the left-out hosts go first, then
    /// the lowest shares, which lower a page the least. Written to the file before it returns,
    /// so what the crawler saw acknowledged survives an index restart.
    pub fn update(&self, named: &BTreeMap<String, SlopCount>) -> Result<(), String> {
        let mut counts = self.counts.lock().unwrap_or_else(|err| err.into_inner());
        for (host, count) in named {
            if count.blocked == 0 && count.ingested == 0 {
                counts.remove(host);
            } else {
                counts.insert(host.clone(), *count);
            }
        }
        if counts.len() > SLOP_HOSTS {
            let mut hosts: Vec<(String, SlopCount)> =
                std::mem::take(&mut *counts).into_iter().collect();
            hosts.sort_by(|(a, x), (b, y)| {
                let named = |host: &String| named.contains_key(host);
                named(b)
                    .cmp(&named(a))
                    .then(share(y).total_cmp(&share(x)))
                    .then(a.cmp(b))
            });
            hosts.truncate(SLOP_HOSTS);
            counts.extend(hosts);
        }
        self.ranking.set_slop_shares(shares(&counts));
        let json = serde_json::to_vec(&*counts).expect("a map of strings to numbers");
        common::store::write(&self.path, &json)
    }

    /// Every host's counts.
    pub fn counts(&self) -> BTreeMap<String, SlopCount> {
        self.counts
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .clone()
    }
}

/// `PUT /slop-counts`: host (without port) → its blocked and ingested public pages, for the
/// hosts the crawler touched since its last send (D0043). The hosts named get their
/// counts, both 0 removes a host, and hosts left out keep theirs (`SlopCounts::update`). 204
/// once the counts are on disk.
pub(crate) async fn put_slop_counts(
    State(slop): State<Arc<SlopCounts>>,
    Json(counts): Json<BTreeMap<String, SlopCount>>,
) -> StatusCode {
    let counts = counts
        .into_iter()
        .map(|(host, count)| (host.to_lowercase(), count))
        .collect();
    match tokio::task::spawn_blocking(move || slop.update(&counts)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT,
        Ok(Err(err)) => {
            tracing::error!("saving the slop counts failed: {err}");
            StatusCode::INTERNAL_SERVER_ERROR
        }
        Err(err) => {
            tracing::error!("slop counts task {}", ended(&err));
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// `GET /slop-counts`: every host's counts, so a restarted crawler continues from them.
pub(crate) async fn get_slop_counts(
    State(slop): State<Arc<SlopCounts>>,
) -> Json<BTreeMap<String, SlopCount>> {
    Json(slop.counts())
}

/// Blocked pages over blocked and ingested ones, as the crawler computed it before the counts
/// moved here (`crawler/src/crawl/blocks.rs`, `slop_shares`).
fn share(count: &SlopCount) -> Score {
    let blocked = f64::from(count.blocked);
    let pages = blocked + f64::from(count.ingested);
    if pages == 0.0 {
        return 0.0;
    }
    (blocked / pages) as Score
}

/// The shares above 0, the hosts the penalty lowers.
fn shares(counts: &BTreeMap<String, SlopCount>) -> HashMap<String, Score> {
    counts
        .iter()
        .filter(|(_, count)| count.blocked > 0)
        .map(|(host, count)| (host.clone(), share(count)))
        .collect()
}

#[cfg(test)]
mod tests;
