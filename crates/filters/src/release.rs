//! Building, signing and serving releases (D0050, D0023). A release holds only the signed
//! manifest and the Bloom file: nothing about votes, counts, days or issuers.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use ed25519_dalek::SigningKey;

use common::bloom;
use common::releases::{BLOCK_TIER_MAX_BYTES, fp_one_in};
use common::subscription::{self, VerifiedRelease};
use common::{OwnFilter, OwnFilters, ReleaseManifest, Tier, signing};

use crate::config::Config;
use crate::state::Filters;
use crate::store::{FilterState, filter_dir};
use crate::{evidence, rules};

/// Longest wait for the node's index to take the entries; tens of MB on the node network.
const SEND_ENTRIES_TIMEOUT: Duration = Duration::from_secs(60);

/// A signed release as served.
#[derive(Clone)]
pub struct Published {
    pub version: u64,
    /// The `SignedManifest` JSON.
    pub manifest: Bytes,
    pub bloom: Bytes,
}

impl Published {
    fn from(release: &VerifiedRelease) -> Published {
        Published {
            version: release.version(),
            manifest: serde_json::to_vec(&release.signed())
                .expect("manifest serialises")
                .into(),
            bloom: Bytes::copy_from_slice(release.bloom.bloom_bytes()),
        }
    }
}

fn release_dir(config: &Config, name: &str) -> PathBuf {
    match name.strip_suffix("-reference") {
        Some(base) => filter_dir(&config.data_dir, base).join("release-reference"),
        None => filter_dir(&config.data_dir, name).join("release"),
    }
}

/// The releases kept from before a restart, so they are served at once.
pub fn load_published(
    config: &Config,
    key: &SigningKey,
    filters: &[FilterState],
) -> HashMap<String, Published> {
    let mut published = HashMap::new();
    for (name, tier) in rules::release_names(filters, true) {
        let dir = release_dir(config, &name);
        match subscription::load(&dir, &key.verifying_key(), tier, config.label_cap) {
            Ok(Some(release)) => {
                published.insert(name, Published::from(&release));
            }
            Ok(None) => {}
            Err(err) => tracing::warn!("kept release not loaded: {err}"),
        }
    }
    published
}

/// Declared capacity of level 1: the entries plus 25 % headroom, at least 1,000, and no more than
/// the tier cap allows. A block release also leaves room under the cap for its deeper levels,
/// which hold about `(known + entries) / fp_one_in` entries (twice that and 64 more are reserved).
/// `None` when the entries alone do not fit.
pub fn capacity(entries: u64, known: u64, tier: Tier, label_cap: u64) -> Option<u64> {
    let p = fp_one_in(tier);
    let reserve = bloom::size(2 * (known + entries) / p + 64, p).0.div_ceil(8);
    let fits = |n: u64| {
        let bytes = bloom::size(n, p).0.div_ceil(8);
        match tier {
            Tier::Block => bytes + reserve <= BLOCK_TIER_MAX_BYTES,
            Tier::Label => bytes <= label_cap,
        }
    };
    let wanted = (entries + entries / 4).max(1_000);
    if fits(wanted) {
        return Some(wanted);
    }
    if !fits(entries) {
        return None;
    }
    // `low` fits, `high` does not.
    let (mut low, mut high) = (entries, wanted);
    while high - low > 1 {
        let middle = low + (high - low) / 2;
        if fits(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    Some(low)
}

/// [`run`] off the async workers, after asking the node's index and crawler for evidence; then
/// the released label-tier filters' entries go to the node's index (`MYRIAD_INDEX_URL`).
pub async fn run_blocking(filters: &Arc<Filters>) -> Result<(), String> {
    evidence::gather(filters).await;
    let building = filters.clone();
    let (entries, released) = tokio::task::spawn_blocking(move || run(&building))
        .await
        // Not the `JoinError` itself: it shows the panic message, which can name an id.
        .map_err(|_| "the release task panicked".to_owned())?;
    if let Some(index) = &filters.config.index_url {
        send_entries(filters, index, entries).await;
    }
    released
}

/// Sends the entries of the label-tier filters just released to the node's index (D0045); a
/// failure is logged, and the next release sends them again.
async fn send_entries(filters: &Filters, index: &str, entries: Vec<OwnFilter>) {
    let body = OwnFilters {
        key: signing::encode_key(&filters.key.verifying_key()),
        filters: entries,
    };
    let sent = reqwest::Client::new()
        .put(format!("{index}/own-filters"))
        .timeout(SEND_ENTRIES_TIMEOUT)
        .json(&body)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status);
    if let Err(err) = sent {
        tracing::warn!("entries not sent to the index: {}", err.without_url());
    }
}

/// Applies the rules, signs verdicts, writes the store and publishes every filter rebuilt from
/// references, verdicts and culls, each with a new seed and a higher version. Also the entries
/// of every label-tier filter released, for the node's index.
pub fn run(filters: &Filters) -> (Vec<OwnFilter>, Result<(), String>) {
    let mut entries = Vec::new();
    let released = run_into(filters, &mut entries);
    (entries, released)
}

fn run_into(filters: &Filters, entries: &mut Vec<OwnFilter>) -> Result<(), String> {
    let _building = filters.release_lock.lock().unwrap();
    let now = filters.now();
    let day = (now / 86_400) as u32;
    let crawled = filters.crawled();
    // Read before the state lock, which `community::take` takes inside the revocations' lock.
    let delegated = filters.delegated_away();
    let builds: Vec<Build> = {
        let mut state = filters.state.lock().unwrap();
        rules::sign_verdicts(&mut state, &filters.config, crawled.as_ref(), day);
        let culls = rules::culls(&state, &filters.config);
        rules::lapse_culls(&mut state, &culls.meeting);
        let culled = culls.culled;
        rules::release_names(&state, false)
            .into_iter()
            // A block filter delegated to another holder is that holder's to release.
            .filter(|(name, _)| !delegated.contains(name))
            .map(|(name, tier)| {
                let members = rules::entries(&state, &name, &culled)
                    .expect("entries knows every name release_names gives");
                // Only a block release is a cascade.
                let known = match tier {
                    Tier::Block => rules::known_unlisted(&state, &members)
                        .into_iter()
                        .collect(),
                    Tier::Label => Vec::new(),
                };
                let base = name.strip_suffix("-reference").unwrap_or(&name);
                let floor = state
                    .iter()
                    .find(|filter| filter.name == base)
                    .map_or(0, |filter| filter.listing.version_floor);
                Build {
                    name,
                    tier,
                    ids: members.into_keys().collect(),
                    known,
                    floor,
                }
            })
            .collect()
    };
    // Collapsed vote and authorship records leave the disk before the release goes out.
    filters.persist()?;
    let mut failed = Vec::new();
    for build in builds {
        let name = build.name.clone();
        let label = (build.tier == Tier::Label).then(|| build.ids.clone());
        match publish(filters, build, now) {
            Ok(version) => {
                if let Some(ids) = label {
                    entries.push(OwnFilter {
                        filter: name,
                        version,
                        ids,
                    });
                }
            }
            Err(err) => {
                tracing::error!("release of {name} failed: {err}");
                failed.push(name);
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("not released: {}", failed.join(", ")))
    }
}

/// What one release is built from.
struct Build {
    name: String,
    tier: Tier,
    /// The entries.
    ids: Vec<String>,
    /// Ids known not to be entries, for a block release's cascade; empty for a label release.
    known: Vec<String>,
    /// The last version of a record taken over from the filter's previous holder.
    floor: u64,
}

/// Builds, signs, saves and serves a release; its version is above the previous one, above
/// `floor` and at least `now`. The version released.
fn publish(filters: &Filters, build: Build, now: u64) -> Result<u64, String> {
    let Build {
        name,
        tier,
        ids,
        known,
        floor,
    } = build;
    let name = name.as_str();
    let config = &filters.config;
    let previous = filters
        .published
        .read()
        .unwrap()
        .get(name)
        .map(|published| published.version);
    // Unix seconds keep versions rising even if the kept release is lost.
    let version = previous
        .map_or(now, |previous| previous.saturating_add(1).max(now))
        .max(floor.saturating_add(1));
    let n = capacity(ids.len() as u64, known.len() as u64, tier, config.label_cap)
        .ok_or_else(|| format!("{} entries exceed the tier cap", ids.len()))?;
    let manifest = ReleaseManifest {
        filter: name.to_owned(),
        tier,
        version,
        expires_at: now + config.release_ttl_secs,
        n,
        fp_one_in: fp_one_in(tier),
        seed: String::new(),
        bloom_sha256: String::new(),
        levels: Vec::new(),
    };
    let built = bloom::build_cascade(manifest, &ids, &known, config.label_cap)
        .map_err(|err| err.to_string())?;
    let signed = signing::sign_manifest(&filters.key, built.manifest().clone());
    let release = VerifiedRelease {
        signature: signed.signature,
        bloom: built,
    };
    let dir = release_dir(config, name);
    subscription::save(&dir, &release).map_err(|err| format!("{}: {err}", dir.display()))?;
    filters
        .published
        .write()
        .unwrap()
        .insert(name.to_owned(), Published::from(&release));
    tracing::info!(
        "released {name} version {version}, {} entries, {} known unlisted ids, {} levels",
        ids.len(),
        known.len(),
        release.bloom.level_count()
    );
    Ok(version)
}

fn serve(filters: &Filters, name: &str, part: fn(&Published) -> Bytes, json: bool) -> Response {
    let Some(body) = filters.published.read().unwrap().get(name).map(part) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let content_type = if json {
        "application/json"
    } else {
        "application/octet-stream"
    };
    ([(header::CONTENT_TYPE, content_type)], body).into_response()
}

pub async fn manifest(State(filters): State<Arc<Filters>>, Path(name): Path<String>) -> Response {
    serve(&filters, &name, |p| p.manifest.clone(), true)
}

pub async fn bloom(State(filters): State<Arc<Filters>>, Path(name): Path<String>) -> Response {
    serve(&filters, &name, |p| p.bloom.clone(), false)
}

#[cfg(test)]
mod tests;
