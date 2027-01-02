//! The crawl's state across restarts (D0036): the frontier, the fetch times of pages, the page
//! counts per host and domain, the robots.txt cache and the bare host seeds still probing, kept
//! per scope in `crawl-state-public.json` and `crawl-state-private.json` of the data directory.
//!
//! The crawl publishes a snapshot at most once per `state_save_interval`; a background task
//! writes it atomically. Private URLs live only in the private file, which only the private
//! crawl reads.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use url::Url;

use common::store;

use super::counts::{scope_status, unix_now};
use super::frontier::Frontier;
use super::urls::{crawlable, domain_key, stays_in_scope};
use super::{Config, Crawler, MAX_URL_BYTES};
use crate::net::Scope;

/// Format version of the files; any other is set aside like a corrupt file.
pub(super) const VERSION: u32 = 1;
/// Largest file written or read. A bigger state is cut down before it is written, and a bigger
/// file on disk is not read, which bounds the memory of a start on a Pi.
pub(super) const MAX_STATE_BYTES: usize = 64 * 1024 * 1024;
/// Default time between two saves of a scope's state; a crash loses at most about two of them.
pub(super) const SAVE_INTERVAL: Duration = Duration::from_secs(30);
/// Default most fetch times kept per scope, the newest ones.
pub(super) const MAX_SAVED_FETCHED: usize = 50_000;

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedState {
    pub(super) version: u32,
    pub(super) saved_at: u64,
    /// Links waiting to be fetched, the ones in flight first.
    #[serde(default)]
    pub(super) queue: Vec<SavedLink>,
    /// Bare host seeds that have not started a crawl yet.
    #[serde(default)]
    pub(super) pending_seeds: Vec<PendingSeed>,
    /// Canonical page id and Unix time of its last fetch.
    #[serde(default)]
    pub(super) fetched: Vec<(String, u64)>,
    #[serde(default)]
    pub(super) hosts: Vec<SavedHost>,
    /// Fetches per registrable domain.
    #[serde(default)]
    pub(super) domains: Vec<(String, u32)>,
    /// Fetches per domain that the volunteered budget has counted; public crawl only.
    #[serde(default)]
    pub(super) followed: Vec<(String, u32)>,
    /// Canonical ids of the pages fetched as ones only a submission leads to.
    #[serde(default)]
    pub(super) followed_pages: Vec<String>,
    /// Contained seeds that redirected to another host, with that host.
    #[serde(default)]
    pub(super) moved: Vec<(String, String)>,
    #[serde(default)]
    pub(super) robots: Vec<SavedRobots>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedLink {
    pub(super) url: String,
    pub(super) depth: u32,
    /// Domain hops of the link's domain; 0 without `MYRIAD_MAX_SITE_HOPS`.
    pub(super) hops: u32,
    /// Whether only a submitted page leads to it.
    #[serde(default)]
    pub(super) followed: bool,
}

/// A bare host seed (D0035): both bases, the retry delays already waited, and the base that
/// answered once one did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PendingSeed {
    pub(crate) bases: [String; 2],
    pub(crate) stage: usize,
    pub(crate) answered: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedHost {
    pub(super) host: String,
    pub(super) fetched: u32,
    pub(super) ingested: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedRobots {
    pub(super) origin: String,
    /// Unix time of the fetch, for the cache's 24-hour life.
    pub(super) fetched_at: u64,
    pub(super) rules: SavedRules,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) enum SavedRules {
    AllowAll,
    /// The file's text. An unreachable file is not saved: a restart should ask again.
    Rules(String),
}

impl SavedState {
    /// The state cut to the bounds of `config`, the newest or first entries kept.
    fn bounded(mut self, config: &Config) -> Self {
        self.queue.truncate(config.max_queued_links.get());
        self.fetched.truncate(config.max_saved_fetched);
        self.hosts.truncate(config.max_hosts.get());
        self.domains.truncate(config.max_hosts.get());
        self.followed.truncate(config.max_hosts.get());
        self.followed_pages.truncate(config.max_saved_fetched);
        self.robots.truncate(config.robots_cache_origins.get());
        self
    }

    /// Whether a crawl has something to continue from.
    fn has_work(&self) -> bool {
        !self.queue.is_empty() || !self.pending_seeds.is_empty()
    }
}

/// The state files' contents in memory: what the crawls last published, the bare host seeds
/// that wait, and which scopes the writer still owes.
#[derive(Default)]
pub(super) struct StateStore {
    published: HashMap<Scope, SavedState>,
    pending: HashMap<Scope, Vec<PendingSeed>>,
    dirty: HashSet<Scope>,
    #[cfg(test)]
    pub(super) writes: usize,
}

/// The pages a crawl fetched with the Unix second of the last fetch, the newest `cap`. A page's
/// entry keeps a restart from fetching it again and, under a revisit interval, from fetching it
/// before the interval has passed; it is the crawler's own record of what the index holds.
pub(super) struct Fetched {
    times: HashMap<String, u64>,
    cap: usize,
}

impl Fetched {
    pub(super) fn new(cap: usize) -> Self {
        Self {
            times: HashMap::new(),
            cap,
        }
    }

    pub(super) fn record(&mut self, id: String, at: u64) {
        self.times.insert(id, at);
        // Trimmed once it has doubled, so the sort is paid once per `cap` pages.
        if self.times.len() > self.cap.saturating_mul(2) {
            let newest = self.newest();
            self.times = newest.into_iter().collect();
        }
    }

    /// The newest `cap` entries, newest first.
    pub(super) fn newest(&self) -> Vec<(String, u64)> {
        let mut all: Vec<(String, u64)> = self
            .times
            .iter()
            .map(|(id, at)| (id.clone(), *at))
            .collect();
        all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        all.truncate(self.cap);
        all
    }

    /// Whether `id` was fetched and, with an `interval` in seconds, within it.
    pub(super) fn recent(&self, id: &str, now: u64, interval: Option<u64>) -> bool {
        self.times
            .get(id)
            .is_some_and(|at| interval.is_none_or(|secs| at.saturating_add(secs) > now))
    }

    pub(super) fn ids(&self) -> impl Iterator<Item = &String> {
        self.times.keys()
    }

    /// The entries fetched within `interval` seconds.
    pub(super) fn within(&self, interval: u64, now: u64) -> HashMap<String, u64> {
        self.times
            .iter()
            .filter(|(_, at)| at.saturating_add(interval) > now)
            .map(|(id, at)| (id.clone(), *at))
            .collect()
    }
}

pub(super) fn file_name(scope: Scope) -> &'static str {
    match scope {
        Scope::Public => "crawl-state-public.json",
        Scope::Private => "crawl-state-private.json",
    }
}

/// The state saved at `path`: `None` for a missing file; a file that cannot be read or parsed,
/// or has another version, is set aside as `<name>.corrupt` (one kept), logged, and gives `None`.
pub(super) fn read_state(path: &Path) -> Option<SavedState> {
    let read = match store::read(path) {
        Ok(None) => return None,
        Ok(Some(bytes)) if bytes.len() > MAX_STATE_BYTES => Err(format!(
            "{} bytes, over the bound of {MAX_STATE_BYTES}",
            bytes.len()
        )),
        Ok(Some(bytes)) => Ok(bytes),
        Err(err) => Err(err),
    };
    match read.and_then(|bytes| parse(&bytes)) {
        Ok(state) => Some(state),
        Err(why) => {
            set_aside(path, &why);
            None
        }
    }
}

/// Parses the file's JSON. The error says where and what kind, never quotes the content, which
/// may hold private URLs.
fn parse(bytes: &[u8]) -> Result<SavedState, String> {
    #[derive(Deserialize)]
    struct Header {
        version: u32,
    }
    let describe = |err: serde_json::Error| {
        format!(
            "{:?} at line {} column {}",
            err.classify(),
            err.line(),
            err.column()
        )
    };
    let header: Header = serde_json::from_slice(bytes).map_err(describe)?;
    if header.version != VERSION {
        return Err(format!(
            "format version {}, this crawler reads {VERSION}",
            header.version
        ));
    }
    serde_json::from_slice(bytes).map_err(describe)
}

fn set_aside(path: &Path, why: &str) {
    let mut name = path.as_os_str().to_owned();
    name.push(".corrupt");
    let aside = std::path::PathBuf::from(name);
    let moved = store::read(path)
        .and_then(|bytes| store::write(&aside, &bytes.unwrap_or_default()))
        .and_then(|()| store::remove(path));
    match moved {
        Ok(()) => tracing::warn!(
            file = %path.display(), aside = %aside.display(), %why,
            "saved crawl state unusable, set aside; the crawl starts empty"
        ),
        Err(err) => tracing::warn!(
            file = %path.display(), %why, %err,
            "saved crawl state unusable and not set aside; the crawl starts empty"
        ),
    }
}

/// Writes `state` to `path` atomically, readable by the owner only. A state over `max_bytes` is
/// cut down first: queue, fetch times and robots entries shrink together to three quarters
/// until it fits.
pub(super) fn write_state(
    path: &Path,
    state: &SavedState,
    max_bytes: usize,
) -> std::io::Result<()> {
    let mut state = state.clone();
    state.version = VERSION;
    let mut json = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
    while json.len() > max_bytes && (!state.queue.is_empty() || !state.fetched.is_empty()) {
        let (queue, fetched, robots) = (
            state.queue.len() * 3 / 4,
            state.fetched.len() * 3 / 4,
            state.robots.len() * 3 / 4,
        );
        state.queue.truncate(queue);
        state.fetched.truncate(fetched);
        state.robots.truncate(robots);
        json = serde_json::to_vec(&state).map_err(std::io::Error::other)?;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    store::write(path, &json).map_err(std::io::Error::other)
}

impl Crawler {
    /// Reads both scopes' files of the data directory into the store; the crawls take their
    /// part at their start.
    pub(super) fn load_state(&self) {
        let Some(dir) = &self.config.data_dir else {
            return;
        };
        let mut store = self.state.lock().unwrap();
        for scope in [Scope::Public, Scope::Private] {
            let Some(mut state) = read_state(&dir.join(file_name(scope))) else {
                continue;
            };
            state = state.bounded(&self.config);
            let pending = std::mem::take(&mut state.pending_seeds);
            tracing::info!(
                ?scope,
                queued = state.queue.len(),
                fetched = state.fetched.len(),
                pending_seeds = pending.len(),
                "crawl state loaded"
            );
            store.pending.insert(scope, pending);
            store.published.insert(scope, state);
        }
    }

    /// Whether the saved state of `scope` has links or host seeds to continue from. The private
    /// crawl continues only from its own seeds.
    pub(crate) fn has_saved(&self, scope: Scope) -> bool {
        scope == Scope::Public && {
            let store = self.state.lock().unwrap();
            store
                .published
                .get(&scope)
                .is_some_and(SavedState::has_work)
                || store.pending.get(&scope).is_some_and(|p| !p.is_empty())
        }
    }

    /// The state `scope` was saved with, for its crawl to continue from; empty without one.
    pub(super) fn saved(&self, scope: Scope) -> SavedState {
        self.state
            .lock()
            .unwrap()
            .published
            .get(&scope)
            .cloned()
            .unwrap_or_default()
    }

    /// Whether the crawls keep their state: a data directory is set.
    pub(super) fn keeps_state(&self) -> bool {
        self.config.data_dir.is_some()
    }

    /// Puts `state` where the writer finds it and wakes the writer.
    pub(super) fn publish_state(&self, scope: Scope, state: SavedState) {
        if !self.keeps_state() {
            return;
        }
        let mut store = self.state.lock().unwrap();
        store.published.insert(scope, state);
        self.touch(&mut store, scope);
    }

    fn touch(&self, store: &mut StateStore, scope: Scope) {
        if self.keeps_state() {
            store.dirty.insert(scope);
            self.state_wake.notify_one();
        }
    }

    /// The bare host seeds to probe: those saved and still waiting, then `hosts` not among them.
    pub(super) fn start_pending(&self, scope: Scope, hosts: &[[Url; 2]]) -> Vec<PendingSeed> {
        let mut store = self.state.lock().unwrap();
        let pending = store.pending.entry(scope).or_default();
        for bases in hosts {
            let key = bases[0].as_str();
            if !pending.iter().any(|seed| seed.bases[0] == key) {
                pending.push(PendingSeed {
                    bases: [bases[0].to_string(), bases[1].to_string()],
                    stage: 0,
                    answered: None,
                });
            }
        }
        let started = pending.clone();
        if !started.is_empty() {
            self.touch(&mut store, scope);
        }
        started
    }

    /// Changes the waiting host seed whose https base is `key`; none matching changes nothing.
    fn with_pending(
        &self,
        scope: Scope,
        key: &str,
        change: impl FnOnce(&mut Vec<PendingSeed>, usize),
    ) {
        let mut store = self.state.lock().unwrap();
        let Some(pending) = store.pending.get_mut(&scope) else {
            return;
        };
        let Some(at) = pending.iter().position(|seed| seed.bases[0] == key) else {
            return;
        };
        change(pending, at);
        self.touch(&mut store, scope);
    }

    /// The seed has waited `stage` retry delays.
    pub(super) fn pending_stage(&self, scope: Scope, key: &str, stage: usize) {
        self.with_pending(scope, key, |pending, at| pending[at].stage = stage);
    }

    /// A base answered; the seed stays saved until its crawl has started.
    pub(super) fn pending_answered(&self, scope: Scope, key: &str, base: &Url) {
        self.with_pending(scope, key, |pending, at| {
            pending[at].answered = Some(base.to_string());
        });
    }

    /// The seed was given up on.
    pub(super) fn pending_gave_up(&self, scope: Scope, key: &str) {
        self.with_pending(scope, key, |pending, at| {
            pending.remove(at);
        });
    }

    /// The crawl of `scope` has the answered seeds in its frontier.
    pub(super) fn clear_pending(&self, scope: Scope) {
        let mut store = self.state.lock().unwrap();
        if store.pending.get(&scope).is_some_and(|p| !p.is_empty()) {
            store.pending.remove(&scope);
            self.touch(&mut store, scope);
        }
    }

    /// The link the crawl may queue again from its saved entry: a crawlable URL within the
    /// bounds and the scope and preferences of this run.
    pub(super) fn restorable(
        &self,
        link: &SavedLink,
        scope: Scope,
        seed_hosts: &HashSet<String>,
    ) -> Option<Url> {
        let url = Url::parse(&link.url).ok().and_then(crawlable)?;
        let config = &self.config;
        (link.url.len() <= MAX_URL_BYTES
            && stays_in_scope(&url, scope, seed_hosts)
            && self.preferred(&url)
            && config.max_depth.is_none_or(|max| link.depth <= max)
            && config.max_site_hops.is_none_or(|max| link.hops <= max))
        .then_some(url)
    }

    /// Takes the saved per-host and per-domain counts and the robots cache of `saved` for `scope`.
    pub(super) fn restore_counts(&self, scope: Scope, saved: &SavedState) {
        let max = self.config.max_hosts.get();
        {
            let mut counts = self.counts.lock().unwrap();
            let hosts = &mut scope_status(&mut counts.status, scope).hosts;
            for saved in saved.hosts.iter().take(max) {
                let host = hosts.entry(saved.host.clone()).or_default();
                host.fetched = host.fetched.max(saved.fetched);
                host.ingested = host.ingested.max(saved.ingested);
            }
            for (domain, fetched) in saved.domains.iter().take(max) {
                let known = counts.domains.entry((scope, domain.clone())).or_default();
                *known = (*known).max(*fetched);
            }
            if scope == Scope::Public {
                for (domain, fetched) in saved.followed.iter().take(max) {
                    let known = counts.followed.entry(domain.clone()).or_default();
                    *known = (*known).max(*fetched);
                }
            }
        }
        self.robots
            .lock()
            .unwrap()
            .restore(scope, &saved.robots, unix_now());
    }

    /// The state of `scope`'s crawl as it stands: `running` fetches first, then the frontier.
    pub(super) fn snapshot<'a>(
        &self,
        scope: Scope,
        frontier: &'a Frontier,
        running: impl Iterator<Item = (&'a Url, u32)>,
        fetched: &Fetched,
    ) -> SavedState {
        let now = unix_now();
        let link = |(url, depth): (&Url, u32)| SavedLink {
            url: url.to_string(),
            depth,
            hops: frontier.hops_of(&domain_key(url.host_str().unwrap_or_default())),
            followed: frontier.is_followed(url),
        };
        let queue = running
            .chain(frontier.links())
            .take(self.config.max_queued_links.get())
            .map(link)
            .collect();
        let max = self.config.max_hosts.get();
        let (hosts, domains, followed) = {
            let mut counts = self.counts.lock().unwrap();
            let followed = match scope {
                Scope::Public => counts
                    .followed
                    .iter()
                    .map(|(domain, fetched)| (domain.clone(), *fetched))
                    .collect(),
                Scope::Private => Vec::new(),
            };
            let hosts = scope_status(&mut counts.status, scope)
                .hosts
                .iter()
                .take(max)
                .map(|(host, counts)| SavedHost {
                    host: host.clone(),
                    fetched: counts.fetched,
                    ingested: counts.ingested,
                })
                .collect();
            let domains = counts
                .domains
                .iter()
                .filter(|((domain_scope, _), _)| *domain_scope == scope)
                .take(max)
                .map(|((_, domain), fetched)| (domain.clone(), *fetched))
                .collect();
            (hosts, domains, followed)
        };
        SavedState {
            version: VERSION,
            saved_at: now,
            queue,
            pending_seeds: Vec::new(),
            fetched: fetched.newest(),
            hosts,
            domains,
            followed,
            followed_pages: frontier.followed_done.iter().cloned().collect(),
            moved: frontier.moved.clone(),
            robots: self
                .robots
                .lock()
                .unwrap()
                .snapshot(scope, now)
                .into_iter()
                .take(self.config.robots_cache_origins.get())
                .collect(),
        }
    }

    /// Writes the scopes that changed since their last write. A failed write is logged and
    /// tried again by the next one.
    pub(crate) async fn flush_state(&self) {
        let Some(dir) = self.config.data_dir.clone() else {
            return;
        };
        let jobs: Vec<(Scope, SavedState)> = {
            let mut store = self.state.lock().unwrap();
            let dirty: Vec<Scope> = store.dirty.drain().collect();
            dirty
                .into_iter()
                .map(|scope| {
                    let mut state = store.published.get(&scope).cloned().unwrap_or_default();
                    state.pending_seeds = store.pending.get(&scope).cloned().unwrap_or_default();
                    state.saved_at = unix_now();
                    (scope, state)
                })
                .collect()
        };
        for (scope, state) in jobs {
            let path = dir.join(file_name(scope));
            let shown = path.clone();
            let written =
                tokio::task::spawn_blocking(move || write_state(&path, &state, MAX_STATE_BYTES))
                    .await;
            let failed = match written {
                Ok(Ok(())) => {
                    #[cfg(test)]
                    {
                        self.state.lock().unwrap().writes += 1;
                    }
                    continue;
                }
                Ok(Err(err)) => err.to_string(),
                Err(err) => err.to_string(),
            };
            tracing::warn!(file = %shown.display(), err = %failed, "crawl state not saved");
            self.state.lock().unwrap().dirty.insert(scope);
            self.state_wake.notify_one();
        }
    }

    /// Writes the changed state, at most once per `state_save_interval`, for ever.
    pub async fn persist_state(self: std::sync::Arc<Self>) {
        let mut last: Option<std::time::Instant> = None;
        loop {
            self.state_wake.notified().await;
            if let Some(last) = last {
                tokio::time::sleep(
                    self.config
                        .state_save_interval
                        .saturating_sub(last.elapsed()),
                )
                .await;
            }
            self.flush_state().await;
            last = Some(std::time::Instant::now());
        }
    }
}
