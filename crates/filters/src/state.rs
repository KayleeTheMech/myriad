//! The service's shared state: the hosted filters, their secrets and releases, and what the
//! routes and background tasks hold in common.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use ed25519_dalek::SigningKey;
use governor::{DefaultKeyedRateLimiter, RateLimiter};
use sha2::{Digest, Sha256};

use common::{FilterIndex, FilterInfo, Tier, signing};

use crate::community;
use crate::config::{Config, FilterMeta};
use crate::holders;
use crate::maintainer;
use crate::release;
use crate::store::{self, FilterState, filter_dir};

/// Unix seconds; injected so tests can move the day.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

pub struct Filters {
    pub config: Config,
    pub key: SigningKey,
    pub public_key: String,
    /// SHA-256 of the maintainer API's bearer token; the token itself is not kept.
    pub maintainer_token: [u8; 32],
    /// SHA-256 of the classifier's token, which opens `POST /classifier/{filter}` and nothing
    /// else; `None` without `MYRIAD_CLASSIFIER_FILTERS`.
    pub classifier_token: Option<[u8; 32]>,
    /// Filter secrets by filter; never leave the service.
    pub secrets: RwLock<HashMap<String, [u8; 32]>>,
    pub clock: Clock,
    /// In the register's order (`filters.json`).
    pub state: Mutex<Vec<FilterState>>,
    pub published: RwLock<HashMap<String, release::Published>>,
    /// Held while writing the store, so an older snapshot never lands after a newer one; holds
    /// the SHA-256 of each file as last written.
    persist_lock: Mutex<HashMap<PathBuf, [u8; 32]>>,
    /// Held while building releases, so the timer and `POST /release` never interleave.
    pub release_lock: Mutex<()>,
    pub per_ip: DefaultKeyedRateLimiter<IpAddr>,
    /// The union of the root's revocation lists taken so far (`community`).
    pub revoked: RwLock<community::Revoked>,
    /// Node keys of the root-certified chains seen since the start, so a tag signed by one is
    /// refused (D0072).
    pub chain_nodes: Mutex<HashSet<String>>,
    /// Crawl evidence (`evidence`), in memory: the `rules::evidence_key`s the engine answered
    /// for its own index or a node other than a tally's issuers.
    pub crawled: Mutex<HashSet<String>>,
    /// `GET /filters`'s answer, signed on the day it holds.
    filter_index: Mutex<Option<FilterIndex>>,
    /// The silence of the holders before this one in block filters' orders (`holders`).
    pub silences: Mutex<holders::Silences>,
}

impl Filters {
    /// Loads or creates the maintainer token, the filters key, the filter secrets and the store in
    /// `MYRIAD_DATA_DIR`.
    pub fn start(config: Config, clock: Clock) -> Result<Arc<Filters>, String> {
        let data_dir = &config.data_dir;
        std::fs::create_dir_all(data_dir)
            .map_err(|err| format!("{}: {err}", data_dir.display()))?;
        let maintainer_token =
            maintainer::load_or_create_token(&data_dir.join("maintainer.token"))?;
        let classifier_token = (!config.classifier_filters.is_empty())
            .then(|| maintainer::load_or_create_token(&data_dir.join("classifier.token")))
            .transpose()?;
        let key = signing::load_or_create(&data_dir.join("filters.key"))?;
        let revoked = community::Revoked::load(data_dir)?;
        let (register, changed) = load_or_seed_register(&config)?;
        let mut secrets = HashMap::new();
        let mut state = Vec::new();
        for listing in register {
            let (secret, mut filter) = open_filter(data_dir, listing)?;
            secrets.insert(filter.name.clone(), secret);
            reclassify(&mut filter, &config, &revoked);
            state.push(filter);
        }
        if changed {
            store::save_register(data_dir, &state)?;
        }
        let published = release::load_published(&config, &key, &state);
        Ok(Arc::new(Filters {
            public_key: signing::encode_key(&key.verifying_key()),
            per_ip: RateLimiter::keyed(config.rate_per_ip),
            maintainer_token,
            classifier_token,
            config,
            key,
            secrets: RwLock::new(secrets),
            clock,
            state: Mutex::new(state),
            published: RwLock::new(published),
            persist_lock: Mutex::default(),
            release_lock: Mutex::new(()),
            revoked: RwLock::new(revoked),
            chain_nodes: Mutex::default(),
            crawled: Mutex::default(),
            filter_index: Mutex::default(),
            silences: Mutex::default(),
        }))
    }

    pub fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Days since the Unix epoch at the service's clock.
    pub fn today(&self) -> u32 {
        (self.now() / 86_400) as u32
    }

    /// Writes the documents of the filters whose state changed since the last write, skipping
    /// those whose bytes equal what this process last wrote, so a vote does not rewrite
    /// `reference.json` and the rest. A filter's documents change together in one transaction.
    pub fn persist(&self) -> Result<(), String> {
        let mut written = self.persist_lock.lock().unwrap();
        let mut files = Vec::new();
        for filter in self.state.lock().unwrap().iter_mut().filter(|l| l.dirty) {
            filter.dirty = false;
            files.extend(filter.files(&filter_dir(&self.config.data_dir, &filter.name)));
        }
        let digests: Vec<[u8; 32]> = files
            .iter()
            .map(|(_, bytes)| Sha256::digest(bytes).into())
            .collect();
        let changed: Vec<(&Path, &[u8])> = files
            .iter()
            .zip(&digests)
            .filter(|((path, _), digest)| written.get(path) != Some(*digest))
            .map(|((path, bytes), _)| (path.as_path(), bytes.as_slice()))
            .collect();
        if let Err(err) = common::store::write_all(&changed) {
            for filter in self.state.lock().unwrap().iter_mut() {
                filter.dirty = true;
            }
            return Err(err);
        }
        for ((path, _), digest) in files.iter().zip(digests) {
            written.insert(path.clone(), digest);
        }
        Ok(())
    }

    /// The signed `GET /filters` answer, signed once a day and kept, as the signature covers only
    /// the day.
    pub fn signed_filter_index(&self) -> FilterIndex {
        let today = self.today();
        let mut cached = self.filter_index.lock().unwrap();
        if let Some(index) = cached.as_ref().filter(|index| index.day == today) {
            return index.clone();
        }
        let index = signing::sign_filter_index(
            &self.key,
            FilterIndex {
                host_key: String::new(),
                day: today,
                filters: self.filter_infos(),
                signature: String::new(),
            },
        );
        *cached = Some(index.clone());
        index
    }

    /// Drops the signed `GET /filters` answer after a filter was created, retired or reopened.
    pub fn filters_changed(&self) {
        *self.filter_index.lock().unwrap() = None;
    }

    /// The block filters this host builds no release of: delegated to other holders (D0061),
    /// or naming it later in the order while an earlier holder answers (D0061). Its last
    /// release is served until it expires.
    pub fn delegated_away(&self) -> HashSet<String> {
        let mut away = self
            .revoked
            .read()
            .unwrap()
            .delegated_away(&self.public_key);
        away.extend(holders::waiting(self));
        away
    }

    /// The crawl evidence for `rules::sign_verdicts`; `None` without `MYRIAD_EVIDENCE_ENGINE_URL`,
    /// which signs without the check.
    pub fn crawled(&self) -> Option<HashSet<String>> {
        let checked = self.config.evidence_engine_url.is_some();
        checked.then(|| self.crawled.lock().unwrap().clone())
    }

    /// The active filters for `GET /filters`, in the register's order.
    fn filter_infos(&self) -> Vec<FilterInfo> {
        let state = self.state.lock().unwrap();
        state
            .iter()
            .filter(|filter| !filter.listing.retired)
            .map(|filter| filter_info(&filter.listing))
            .collect()
    }
}

pub use common::unix_now;

/// A filter as `GET /filters` names it, with its tier; whether a label filter favors or
/// disfavors is the subscriber's choice (D0040, D0059).
pub fn filter_info(listing: &store::Listing) -> FilterInfo {
    FilterInfo {
        name: listing.name.clone(),
        tier: listing.tier,
        tone: listing.tone.clone(),
        title: listing.title.clone(),
        description: listing.description.clone(),
        criteria: listing.criteria.clone(),
    }
}

/// The filter directory of `listing` with its secret, created on first use, and its state.
pub fn open_filter(
    data_dir: &Path,
    listing: store::Listing,
) -> Result<([u8; 32], FilterState), String> {
    let dir = filter_dir(data_dir, &listing.name);
    std::fs::create_dir_all(&dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    // 32 random bytes in the key file format: created with the filter, never rewritten.
    let secret = signing::load_or_create(&dir.join("secret"))?.to_bytes();
    Ok((secret, FilterState::load(&dir, listing)?))
}

/// Pending votes that would no longer count become reports, so lowering an issuer's trust or
/// revoking its key takes effect for every vote not yet in a verdict. A vote counts while its
/// issuer is not revoked and is accepted, or its vote came through the configured root.
pub fn reclassify(filter: &mut FilterState, config: &Config, revoked: &community::Revoked) {
    let root = config.root.as_ref().map(|root| root.key.as_str());
    let mut demoted = Vec::new();
    filter.pending.retain(|id, tally| {
        tally.retain(|_, vote| {
            let keep = !revoked.node(&vote.issuer)
                && (config.accepted_issuers.contains(&vote.issuer)
                    || root.is_some_and(|root| vote.root.as_deref() == Some(root)));
            if !keep {
                demoted.push(id.clone());
            }
            keep
        });
        !tally.is_empty()
    });
    for id in demoted {
        // Past the report cap the demoted vote is dropped, like a new report would be.
        filter.report(&id);
    }
}

/// The register of hosted filters and whether it must be written: on the first start seeded from
/// `MYRIAD_FILTERS` and `MYRIAD_FILTERS_META`; afterwards the store's, with `MYRIAD_FILTERS` read
/// only for block filters missing from it, which are configuration (D0058).
fn load_or_seed_register(config: &Config) -> Result<(Vec<store::Listing>, bool), String> {
    let seeded = |name: &String, tier: Tier| {
        let meta = config.filters_meta.iter().find(|meta| &meta.name == name);
        let field = |pick: fn(&FilterMeta) -> &Option<String>| meta.and_then(|m| pick(m).clone());
        store::Listing {
            name: name.clone(),
            tier,
            retired: false,
            title: field(|m| &m.title),
            description: field(|m| &m.description),
            criteria: field(|m| &m.criteria),
            tone: field(|m| &m.tone),
            version_floor: 0,
        }
    };
    let Some(mut register) = store::load_register(&config.data_dir)? else {
        let register = config
            .filters
            .iter()
            .map(|(name, tier)| seeded(name, *tier))
            .collect();
        return Ok((register, true));
    };
    let mut changed = false;
    for (name, tier) in &config.filters {
        if register.iter().any(|listing| &listing.name == name) {
            continue;
        }
        if *tier == Tier::Block {
            tracing::info!("block filter {name} from MYRIAD_FILTERS added to the store");
            register.push(seeded(name, *tier));
            changed = true;
        } else {
            tracing::warn!(
                "label filter {name} in MYRIAD_FILTERS but not in the store: ignored, as the store \
                 is the record once seeded; create it on the dashboard"
            );
        }
    }
    Ok((register, changed))
}

#[cfg(test)]
mod tests;
