//! Block filters from the engine (D0052, D0053): checked before a page is fetched
//! and again before it is ingested, public scope only; purges from the index on a new release
//! and of denied domains (D0026); and the per-host slop counts behind the index's adjacency penalty (D0043).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::Duration;

use url::Url;

use common::bloom::Bloom;
use common::subscription::{self, EngineFilters, LocalFilter};
use common::{
    DeleteRequest, FILTER_EVENTS, FilterEvent, FilterEventKind, SlopCount, Tier, unix_now,
};

use super::Crawler;

/// The label filter whose domains the crawl prefers.
const USEFUL_FILTER: &str = "useful";
/// Wait between tries of the first engine poll.
const FIRST_POLL_RETRY: Duration = Duration::from_secs(1);
/// Changes within this time after the first go to the index together.
const SYNC_DELAY: Duration = Duration::from_secs(1);
/// Wait before sending again after the index refused or was unreachable.
const SYNC_RETRY: Duration = Duration::from_secs(5);
/// Ids per `POST /delete`, well below the index's 2 MB body limit.
const DELETE_BATCH: usize = 1000;
/// Hosts per `PUT /slop-counts`: about 400 KB with long host names, far below the body limit.
pub(super) const SLOP_BATCH: usize = 5_000;
/// Cap of the index's `GET /slop-counts` answer: its 100,000 hosts (`SLOP_HOSTS` in the index)
/// at the longest host names and counts come to about 30 MB.
const MAX_SLOP_COUNTS_BYTES: usize = 32 * 1024 * 1024;
/// Canonical ids of the latest ingested pages, for the purge's deletes. The index purges by a
/// new release itself; these cover pages it took after its purge and before the crawler's.
/// At most about 20 MB with 2 KB ids.
pub(super) const RECENT_IDS: usize = 10_000;

/// What the slop counts hold, and what the index has yet to hear.
pub(super) struct Slop {
    /// Counts by host slot; `host_slots` maps the host, lowercase and without port, to its slot.
    /// One entry per host with a counted page or counts from the index, never dropped.
    hosts: Vec<HostPages>,
    host_slots: HashMap<String, u32>,
    /// The latest counted public pages by keyed 64-bit hash of their canonical id, at most
    /// `capacity` (`MYRIAD_MAX_SEEN_LINKS`), the oldest forgotten first. They keep the counts
    /// free of doubles and let a purge test held pages against a new release's filter.
    pages: HashMap<u64, Page>,
    order: VecDeque<u64>,
    hasher: RandomState,
    capacity: usize,
    /// Canonical ids of the latest ingested pages, at most `RECENT_IDS`.
    recent: VecDeque<String>,
    /// Canonical page ids and domain ids waiting for `POST /delete`.
    delete_pages: HashSet<String>,
    delete_domains: HashSet<String>,
    /// Slots of the `shared` hosts whose counts changed since the index last took them.
    touched: HashSet<u32>,
    /// The index's counts (`GET /slop-counts`) arrived; nothing is sent before.
    loaded: bool,
    /// The engine's block filters as the last poll left them, with their missing-answer counts;
    /// `Crawler::blocks` holds the ones with files.
    filters: HashMap<String, LocalFilter>,
    /// The latest block events for `/status`, at most `FILTER_EVENTS`, oldest first.
    events: VecDeque<FilterEvent>,
}

/// Public pages of one host. A forgotten page stays counted, so the counts are exact as long as
/// no page was forgotten; after that a page counted again or purged unnoticed skews them.
struct HostPages {
    name: String,
    /// Ingested and not purged, since this crawler started.
    ingested: u64,
    /// Refused by a block filter, or purged after a new release, since this crawler started.
    blocked: u64,
    /// The index's counts when this crawler started. A crawl from the seeds meets the pages
    /// counted before again, so the counts sent are the larger of these and this run's, per
    /// field, which counts no page twice and keeps growing once this run passes them.
    base: SlopCount,
    /// Had a blocked page once, or the index holds counts for it: its counts go to the index
    /// whenever they change, also when none is blocked any more (a share of 0).
    shared: bool,
}

impl HostPages {
    /// The counts the index gets.
    fn sent(&self) -> SlopCount {
        let field = |base: u32, own: u64| base.max(u32::try_from(own).unwrap_or(u32::MAX));
        SlopCount {
            blocked: field(self.base.blocked, self.blocked),
            ingested: field(self.base.ingested, self.ingested),
        }
    }
}

struct Page {
    host: u32,
    blocked: bool,
    /// The canonical page id, without `page:`.
    id: Box<str>,
}

/// A page a block release holds: its canonical page id, its domain id when the release holds
/// the whole domain, and the filter of that release.
pub(super) struct Blocked {
    page: String,
    domain: Option<String>,
    filter: String,
}

/// The slop share the index derives from a host's counts.
#[cfg(test)]
pub(super) fn share(count: SlopCount) -> f64 {
    let blocked = f64::from(count.blocked);
    blocked / (blocked + f64::from(count.ingested))
}

impl Slop {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            hosts: Vec::new(),
            host_slots: HashMap::new(),
            pages: HashMap::new(),
            order: VecDeque::new(),
            hasher: RandomState::new(),
            capacity,
            recent: VecDeque::new(),
            delete_pages: HashSet::new(),
            delete_domains: HashSet::new(),
            touched: HashSet::new(),
            loaded: false,
            filters: HashMap::new(),
            events: VecDeque::new(),
        }
    }

    /// Adds an event for `/status`, dropping the oldest beyond `FILTER_EVENTS`.
    fn record(&mut self, kind: FilterEventKind, filter: &str, subject: String) {
        if self.events.len() >= FILTER_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(FilterEvent {
            at: unix_now(),
            kind,
            filter: filter.to_owned(),
            subject,
        });
    }

    /// The slot of host `name`, a new one with no counts if it has none.
    fn slot(&mut self, name: &str) -> u32 {
        if let Some(&slot) = self.host_slots.get(name) {
            return slot;
        }
        let slot = u32::try_from(self.hosts.len()).expect("memory runs out before 2^32 hosts");
        self.hosts.push(HostPages {
            name: name.to_owned(),
            ingested: 0,
            blocked: 0,
            base: SlopCount::default(),
            shared: false,
        });
        self.host_slots.insert(name.to_owned(), slot);
        slot
    }

    /// Has the host's counts sent if the index holds or is to hold them.
    fn touch(&mut self, slot: u32) {
        if self.hosts[slot as usize].shared {
            self.touched.insert(slot);
        }
    }

    /// Takes the index's counts as the hosts' bases. A host counted here before they arrived
    /// is sent again if its counts passed its base.
    fn load(&mut self, counts: BTreeMap<String, SlopCount>) {
        for (name, count) in counts {
            let slot = self.slot(&name);
            let host = &mut self.hosts[slot as usize];
            host.base = count;
            host.shared = true;
            if host.sent() != count {
                self.touched.insert(slot);
            }
        }
        self.loaded = true;
    }

    /// Counts `page` of `url`'s host as blocked or ingested; a page already counted moves
    /// between the two. True if the counts changed.
    fn count(&mut self, url: &Url, page: &str, blocked: bool) -> bool {
        let hash = self.hasher.hash_one(page);
        if let Some(known) = self.pages.get_mut(&hash) {
            if known.blocked == blocked {
                return false;
            }
            known.blocked = blocked;
            let slot = known.host;
            let host = &mut self.hosts[slot as usize];
            if blocked {
                host.ingested -= 1;
                host.blocked += 1;
                host.shared = true;
            } else {
                host.blocked -= 1;
                host.ingested += 1;
            }
            self.touch(slot);
            return true;
        }
        let slot = self.slot(url.host_str().unwrap_or_default());
        let host = &mut self.hosts[slot as usize];
        if blocked {
            host.blocked += 1;
            host.shared = true;
        } else {
            host.ingested += 1;
        }
        self.touch(slot);
        self.pages.insert(
            hash,
            Page {
                host: slot,
                blocked,
                id: page.into(),
            },
        );
        self.order.push_back(hash);
        if self.order.len() > self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.pages.remove(&oldest);
        }
        true
    }

    /// Counts a held page as blocked for its host, and has it, or its held domain, deleted, as
    /// they may be in the index. A page of a culled domain counts only for a host counted
    /// before: a host first met after the cull never gets an ingested page and none of its
    /// pages stays in the index, so its share would change no ranking. This keeps links into a
    /// culled domain (any number of made-up subdomains, refused without a request) from growing
    /// the host counts, the page record, the deletes and the index's count map without bound.
    fn count_blocked(&mut self, url: &Url, blocked: Blocked) {
        self.record(
            FilterEventKind::PageBlocked,
            &blocked.filter,
            url.to_string(),
        );
        match blocked.domain {
            Some(domain) => {
                self.delete_domains.insert(domain);
                if self
                    .host_slots
                    .contains_key(url.host_str().unwrap_or_default())
                {
                    self.count(url, &blocked.page, true);
                }
            }
            None => {
                self.count(url, &blocked.page, true);
                self.delete_pages.insert(blocked.page);
            }
        }
    }

    /// Has a held page, or its held domain, deleted from the index without counting it or
    /// recording an event.
    fn delete_held(&mut self, blocked: Blocked) {
        match blocked.domain {
            Some(domain) => self.delete_domains.insert(domain),
            None => self.delete_pages.insert(blocked.page),
        };
    }
}

impl Crawler {
    /// The first poll, before the crawls start: tried again every second until
    /// the engine answers with the files of every block filter, for `filters.wait` (a poll under
    /// way is not cut short). After that the crawls start anyway, with whatever arrived, and the
    /// regular polls catch up.
    pub async fn wait_for_engine(&self, filters: &EngineFilters) {
        let deadline = tokio::time::Instant::now() + filters.wait;
        loop {
            if self.poll_engine(&filters.url, filters.label_cap).await {
                return;
            }
            if tokio::time::Instant::now() + FIRST_POLL_RETRY > deadline {
                tracing::warn!(
                    "no complete answer from the engine within MYRIAD_FILTER_WAIT_SECS={}; \
                     crawling without its block filters until a later poll brings them",
                    filters.wait.as_secs()
                );
                return;
            }
            tokio::time::sleep(FIRST_POLL_RETRY).await;
        }
    }

    /// Polls the engine's `GET /filters` every `filters.every` for ever, starting after the first
    /// wait; the caller polls once before the crawls start.
    pub async fn follow_engine(self: Arc<Self>, filters: EngineFilters) {
        loop {
            tokio::time::sleep(filters.every).await;
            self.poll_engine(&filters.url, filters.label_cap).await;
        }
    }

    /// Takes the engine's block releases (`subscription::poll_local`: files fetched only for a
    /// changed manifest, kept when that fails, a filter kept over one answer that lacks it).
    /// Pages and domains a new release holds are purged from the index. Failures are logged.
    /// True when the engine answered and the files of every block filter it named arrived.
    pub async fn poll_engine(&self, engine_url: &str, label_cap: u64) -> bool {
        match self.take_releases(engine_url, label_cap).await {
            Ok(complete) => complete,
            Err(err) => {
                tracing::warn!("filters from the engine: {err}");
                false
            }
        }
    }

    async fn take_releases(&self, engine_url: &str, label_cap: u64) -> Result<bool, String> {
        let held = self.slop.lock().unwrap().filters.clone();
        // The index client: no proxy and no redirects, for the node's own services.
        let tiers = [Tier::Block, Tier::Label];
        let polled =
            subscription::poll_local(&self.index, engine_url, &tiers, &held, label_cap).await?;
        let blocks: HashMap<String, Arc<Bloom>> = polled
            .filters()
            .filter(|(name, _)| polled.filters[*name].tier == Tier::Block)
            .map(|(name, bloom)| (name.clone(), Arc::clone(bloom)))
            .collect();
        *self.useful.write().unwrap() = polled
            .filters
            .get(USEFUL_FILTER)
            .filter(|filter| filter.tier == Tier::Label)
            .and_then(|filter| filter.bloom.clone());
        *self.nofollow.write().unwrap() = polled
            .filters()
            .filter(|(name, _)| self.config.nofollow_filters.contains(name))
            .map(|(_, bloom)| Arc::clone(bloom))
            .collect();
        // A new release by the name this node holds it under, which differs from its manifest's
        // filter for a second host's filter of a name already subscribed.
        let new: Vec<(String, Arc<Bloom>)> = polled
            .new
            .iter()
            .filter_map(|release| {
                let (name, _) = blocks.iter().find(|(_, held)| Arc::ptr_eq(held, release))?;
                Some((name.clone(), Arc::clone(release)))
            })
            .collect();
        // Swapped before the purge, so an ingest that ends after the purge sees the new release.
        *self.blocks.write().unwrap() = Arc::new(blocks);
        self.slop.lock().unwrap().filters = polled.filters;
        if !new.is_empty() {
            self.purge(&new);
        }
        Ok(polled.failed == 0)
    }

    /// The page if a block release's filter tests positive for it or its domain.
    pub(super) fn blocked(&self, url: &Url) -> Option<Blocked> {
        let blocks = Arc::clone(&*self.blocks.read().unwrap());
        if blocks.is_empty() {
            return None;
        }
        let page = common::canonical_page_id(url.as_str()).ok()?;
        let holder = |id: &str| {
            blocks
                .iter()
                .find(|(_, bloom)| bloom.contains(id))
                .map(|(filter, _)| filter.clone())
        };
        let domain = url.host_str().and_then(|host| common::domain_id(host).ok());
        if let Some(domain) = domain
            && let Some(filter) = holder(&format!("domain:{domain}"))
        {
            return Some(Blocked {
                page,
                domain: Some(domain),
                filter,
            });
        }
        let filter = holder(&format!("page:{page}"))?;
        Some(Blocked {
            page,
            domain: None,
            filter,
        })
    }

    /// Whether a release of `MYRIAD_NOFOLLOW_FILTERS` holds the page or its domain.
    pub(super) fn nofollow_listed(&self, url: &Url) -> bool {
        let filters = self.nofollow.read().unwrap();
        if filters.is_empty() {
            return false;
        }
        let page = common::canonical_page_id(url.as_str()).map(|id| format!("page:{id}"));
        let domain = url
            .host_str()
            .and_then(|host| common::domain_id(host).ok())
            .map(|id| format!("domain:{id}"));
        [page.ok(), domain]
            .into_iter()
            .flatten()
            .filter(|id| !common::is_unlabelable(id))
            .any(|id| filters.iter().any(|bloom| bloom.contains(&id)))
    }

    /// Whether a block release holds the page of the public crawl. A held page counts as
    /// blocked for its host and goes to `POST /delete`, as it may be in the index from before a
    /// restart; so does a held domain.
    pub(super) fn refuse(&self, url: &Url) -> bool {
        let Some(blocked) = self.blocked(url) else {
            return false;
        };
        self.slop.lock().unwrap().count_blocked(url, blocked);
        self.sync.notify_one();
        true
    }

    /// Counts a page the public index accepted, unless a block release holds it by now; then it
    /// is refused as in `refuse` and false returned. The check runs under the lock `purge` takes
    /// after a new release is swapped in, so such a release either is seen here or finds the
    /// page among the ingested ones. A `peer` result held by now is only deleted, as its URL
    /// must not reach `/status`.
    pub(super) fn ingested(&self, url: &Url, peer: bool) -> bool {
        let mut slop = self.slop.lock().unwrap();
        if let Some(blocked) = self.blocked(url) {
            if peer {
                slop.delete_held(blocked);
            } else {
                slop.count_blocked(url, blocked);
            }
            drop(slop);
            self.sync.notify_one();
            return false;
        }
        let Ok(page) = common::canonical_page_id(url.as_str()) else {
            return true;
        };
        if slop.recent.len() >= RECENT_IDS {
            slop.recent.pop_front();
        }
        slop.recent.push_back(page.clone());
        slop.count(url, &page, false);
        if !slop.touched.is_empty() {
            drop(slop);
            self.sync.notify_one();
        }
        true
    }

    /// Moves the counted ingested pages that `new` releases hold, by page or by domain, to
    /// blocked. Held domains among the hosts seen go to `POST /delete`, and so do held pages
    /// among the recent ids; the index's own purge covers the rest.
    fn purge(&self, new: &[(String, Arc<Bloom>)]) {
        let holder = |id: &str| {
            new.iter()
                .find(|(_, bloom)| bloom.contains(id))
                .map(|(name, _)| name.clone())
        };
        let seen: Vec<String> = self
            .counts
            .lock()
            .unwrap()
            .status
            .public
            .hosts
            .keys()
            .cloned()
            .collect();
        let mut slop = self.slop.lock().unwrap();
        let slop = &mut *slop;
        let names: HashSet<&String> = seen
            .iter()
            .chain(slop.hosts.iter().map(|host| &host.name))
            .collect();
        let mut culled = HashSet::new();
        let mut culled_domains = HashMap::new();
        for name in names {
            if let Ok(domain) = common::domain_id(name)
                && let Some(filter) = holder(&format!("domain:{domain}"))
            {
                if let Some(&slot) = slop.host_slots.get(name) {
                    culled.insert(slot);
                }
                culled_domains.insert(domain, filter);
            }
        }
        for (domain, filter) in culled_domains {
            slop.record(FilterEventKind::DomainCulled, &filter, domain.clone());
            slop.delete_domains.insert(domain);
        }
        let mut purged = HashSet::new();
        let mut id = String::new();
        for (hash, page) in &mut slop.pages {
            if page.blocked {
                continue;
            }
            let domain_held = culled.contains(&page.host);
            id.clear();
            id.push_str("page:");
            id.push_str(&page.id);
            if domain_held || holder(&id).is_some() {
                page.blocked = true;
                let host = &mut slop.hosts[page.host as usize];
                host.ingested -= 1;
                host.blocked += 1;
                host.shared = true;
                slop.touched.insert(page.host);
                if !domain_held {
                    purged.insert(*hash);
                }
            }
        }
        if !purged.is_empty() {
            let held = slop
                .recent
                .iter()
                .filter(|page| purged.contains(&slop.hasher.hash_one(page.as_str())));
            slop.delete_pages.extend(held.cloned());
        }
        if !slop.touched.is_empty() || !slop.delete_domains.is_empty() {
            self.sync.notify_one();
        }
    }

    /// Blocked pages by host, hosts without one left out, and the latest block events, for
    /// `/status`.
    pub(super) fn block_status(&self) -> (Vec<(String, u64)>, Vec<FilterEvent>) {
        let slop = self.slop.lock().unwrap();
        let blocked = slop
            .hosts
            .iter()
            .filter(|host| host.blocked > 0)
            .map(|host| (host.name.clone(), host.blocked))
            .collect();
        (blocked, slop.events.iter().cloned().collect())
    }

    /// The share the index derives from the counts it gets, blocked / (blocked + ingested), per
    /// host whose counts it holds or is to hold; 0.0 once none is blocked any more.
    #[cfg(test)]
    pub(super) fn slop_shares(&self) -> HashMap<String, f64> {
        let slop = self.slop.lock().unwrap();
        slop.hosts
            .iter()
            .filter(|host| host.shared)
            .map(|host| (host.name.clone(), share(host.sent())))
            .collect()
    }

    /// Counts a public page of `url` as blocked or ingested, as a crawl would.
    #[cfg(test)]
    pub(super) fn count_page(&self, url: &Url, blocked: bool) {
        let page = common::canonical_page_id(url.as_str()).unwrap();
        self.slop.lock().unwrap().count(url, &page, blocked);
    }

    /// Pages and recent ids the slop counts hold, for the bound's test.
    #[cfg(test)]
    pub(super) fn slop_held(&self) -> (usize, usize) {
        let slop = self.slop.lock().unwrap();
        (slop.pages.len(), slop.recent.len())
    }

    /// Has the public index delete the pages of the denied domains it took before they were denied.
    /// Queued for `sync_index`, which sends them until the index takes them.
    pub fn purge_denied_domains(&self) {
        let denied = &self.config.deny_domains;
        if denied.is_empty() {
            return;
        }
        let mut slop = self.slop.lock().unwrap();
        slop.delete_domains.extend(denied.iter().cloned());
        tracing::info!(
            domains = denied.len(),
            "deleting denied domains from the public index"
        );
        self.sync.notify_one();
    }

    /// Sends pending deletes and due slop counts to the index, debounced, for ever.
    pub async fn sync_index(self: Arc<Self>) {
        loop {
            self.sync.notified().await;
            tokio::time::sleep(SYNC_DELAY).await;
            if !self.flush().await {
                tokio::time::sleep(SYNC_RETRY).await;
                self.sync.notify_one();
            }
        }
    }

    /// One round of `POST /delete` batches, then `PUT /slop-counts` with the touched hosts'
    /// counts in batches of `SLOP_BATCH`, after `GET /slop-counts` once to continue from the
    /// index's; false if the index did not take everything, which stays pending.
    pub(super) async fn flush(&self) -> bool {
        let (pages, domains) = {
            let mut slop = self.slop.lock().unwrap();
            (
                std::mem::take(&mut slop.delete_pages),
                std::mem::take(&mut slop.delete_domains),
            )
        };
        let mut domains: Vec<String> = domains.into_iter().collect();
        let mut pages: Vec<String> = pages.into_iter().collect();
        while !domains.is_empty() || !pages.is_empty() {
            let take_domains = domains.len().min(DELETE_BATCH);
            let take_pages = pages.len().min(DELETE_BATCH - take_domains);
            let request = DeleteRequest {
                domains: domains[..take_domains].to_vec(),
                pages: pages[..take_pages].to_vec(),
            };
            if !self
                .send(self.index.post(self.index_route("delete")).json(&request))
                .await
            {
                let mut slop = self.slop.lock().unwrap();
                slop.delete_domains.extend(domains);
                slop.delete_pages.extend(pages);
                return false;
            }
            domains.drain(..take_domains);
            pages.drain(..take_pages);
        }
        let (due, loaded) = {
            let slop = self.slop.lock().unwrap();
            (!slop.touched.is_empty(), slop.loaded)
        };
        if !due {
            return true;
        }
        if !loaded {
            let Some(counts) = self.index_counts().await else {
                return false;
            };
            self.slop.lock().unwrap().load(counts);
        }
        let touched: Vec<u32> = std::mem::take(&mut self.slop.lock().unwrap().touched)
            .into_iter()
            .collect();
        for (n, batch) in touched.chunks(SLOP_BATCH).enumerate() {
            let counts: BTreeMap<String, SlopCount> = {
                let slop = self.slop.lock().unwrap();
                batch
                    .iter()
                    .map(|&slot| {
                        let host = &slop.hosts[slot as usize];
                        (host.name.clone(), host.sent())
                    })
                    .collect()
            };
            let request = self
                .index
                .put(self.index_route("slop-counts"))
                .json(&counts);
            if !self.send(request).await {
                let unsent = &touched[n * SLOP_BATCH..];
                self.slop.lock().unwrap().touched.extend(unsent);
                return false;
            }
        }
        true
    }

    /// The index's `GET /slop-counts`; `None`, logged, if it does not answer with them.
    async fn index_counts(&self) -> Option<BTreeMap<String, SlopCount>> {
        let url = Url::parse(&self.index_route("slop-counts")).ok()?;
        self.index_json(url, MAX_SLOP_COUNTS_BYTES)
            .await
            .map_err(|err| tracing::warn!("slop counts from the index: {err}"))
            .ok()
    }

    fn index_route(&self, route: &str) -> String {
        format!("{}/{route}", self.index_url)
    }

    async fn send(&self, request: reqwest::RequestBuilder) -> bool {
        match request
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
        {
            Ok(_) => true,
            Err(err) => {
                tracing::warn!("index update failed: {}", err.without_url());
                false
            }
        }
    }
}
