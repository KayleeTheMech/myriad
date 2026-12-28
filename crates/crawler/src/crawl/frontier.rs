use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::time::{Duration, Instant};

use url::Url;

use super::Config;

/// One crawl's links waiting to be fetched, with their depth, and the links already queued.
pub(super) struct Frontier {
    pub(super) queue: VecDeque<(Url, u32)>,
    max_queued: usize,
    pub(super) seen: Seen,
    /// New links not queued because the frontier was full.
    pub(super) dropped_full: u64,
    /// Links of a busy host dropped beyond `max_parked`.
    pub(super) dropped_parked: u64,
    /// Hosts with a fetch task that holds the host's turn, and their links waiting for it.
    busy: HashSet<String>,
    parked: HashMap<String, VecDeque<(Url, u32)>>,
    pub(super) parked_len: usize,
    /// Links one host may have parked: `max_queued` shared by the workers, so a heavily linked
    /// host with a long `Crawl-delay` fills no more of the frontier than its one worker's share.
    max_parked: usize,
    /// Links waiting per host, queued or parked, for `/status`; `changed` names the hosts whose
    /// count moved since the crawl last published them.
    pub(super) waiting: HashMap<String, u32>,
    pub(super) changed: HashSet<String>,
    /// The fewest domain hops (links that left a domain) any path to each domain has needed.
    /// A page's links take the count of its domain as the crawl holds it when the page is done,
    /// so a later, shorter path lowers the count for every page of the domain. Kept only under
    /// a limit, so an unlimited crawl neither holds it nor meets its bound.
    hops: HashMap<String, u32>,
    /// `max_site_hops`, also the count a revisited page's domain gets when the crawl has not
    /// reached it, so a revisit never opens a further domain.
    max_hops: Option<u32>,
    /// Domains held in `hops`; as many as the seen set holds links, so a long crawl cannot grow it.
    max_domains: usize,
}

impl Frontier {
    pub(super) fn new(config: &Config, workers: usize) -> Self {
        let max_queued = config.max_queued_links.get();
        Self {
            queue: VecDeque::new(),
            max_queued,
            seen: Seen::new(config.max_seen_links.get()),
            dropped_full: 0,
            dropped_parked: 0,
            busy: HashSet::new(),
            parked: HashMap::new(),
            parked_len: 0,
            max_parked: (max_queued / workers.max(1)).max(1),
            waiting: HashMap::new(),
            changed: HashSet::new(),
            hops: HashMap::new(),
            max_hops: config.max_site_hops,
            max_domains: config.max_seen_links.get(),
        }
    }

    /// The links that wait, queued ones first, then the parked ones; for the saved state.
    pub(super) fn links(&self) -> impl Iterator<Item = (&Url, u32)> {
        let parked = self.parked.values().flatten();
        self.queue
            .iter()
            .chain(parked)
            .map(|(url, depth)| (url, *depth))
    }

    /// Records that `domain` can be reached with `hops` domain hops, keeping the smaller count.
    pub(super) fn reach(&mut self, domain: &str, hops: u32) {
        if self.max_hops.is_none() {
            return;
        }
        match self.hops.get_mut(domain) {
            Some(known) => *known = (*known).min(hops),
            None => {
                self.hops.insert(domain.to_owned(), hops);
            }
        }
    }

    /// The domain hops `domain` was reached with; 0 for a domain the crawl has not met.
    pub(super) fn hops_of(&self, domain: &str) -> u32 {
        self.hops.get(domain).copied().unwrap_or(0)
    }

    /// `push` for a link or seed of `domain`, reached with `hops` domain hops.
    /// A link of a new domain is dropped once `max_domains` are held, rather than left without a
    /// count, which would read as 0 hops; and a domain is held only once a link of it is queued.
    pub(super) fn push_hopped(&mut self, url: Url, depth: u32, domain: &str, hops: u32) {
        self.push_reached(url, depth, domain, hops, false);
    }

    /// Queues a seed found during the crawl ahead of all waiting links, so a submitted page is fetched next.
    /// Of several seeds, the last one added goes first.
    pub(super) fn push_seed(&mut self, url: Url, domain: &str) {
        self.push_reached(url, 0, domain, 0, true);
    }

    fn push_reached(&mut self, url: Url, depth: u32, domain: &str, hops: u32, first: bool) {
        if self.max_hops.is_none() {
            self.push_unseen(url, depth, first);
            return;
        }
        let known = self.hops.contains_key(domain);
        if !known && self.hops.len() >= self.max_domains {
            self.dropped_full += 1;
            return;
        }
        if self.push_unseen(url, depth, first) || known {
            self.reach(domain, hops);
        }
    }

    /// Queues a link without a domain hop count, for tests.
    #[cfg(test)]
    pub(super) fn push(&mut self, url: Url, depth: u32) -> bool {
        self.push_unseen(url, depth, false)
    }

    /// Queues or parks a link not seen before and returns whether it did; a busy host's links are parked at once.
    /// A link dropped for a full frontier is not marked as seen, so a later page can queue it again.
    fn push_unseen(&mut self, url: Url, depth: u32, first: bool) -> bool {
        let Ok(id) = common::canonical_page_id(url.as_str()) else {
            return false;
        };
        if self.seen.contains(&id) {
            return false;
        }
        self.enqueue(url, depth, &id, first)
    }

    /// Queues a page of the index for its revisit, at depth 0, seen or not. `None` if the
    /// frontier is full or the page's host has its share parked; else whether the page is new
    /// to this crawl, which decides whether its fetch counts toward the page limits.
    pub(super) fn push_revisit(&mut self, url: Url) -> Option<bool> {
        let id = common::canonical_page_id(url.as_str()).ok()?;
        let new = !self.seen.contains(&id);
        let domain = super::urls::domain_key(url.host_str().unwrap_or_default());
        if let Some(max) = self.max_hops
            && !self.hops.contains_key(&domain)
        {
            if self.hops.len() >= self.max_domains {
                return None;
            }
            self.hops.insert(domain, max);
        }
        self.enqueue(url, 0, &id, false).then_some(new)
    }

    /// The next link to fetch, and whether its task holds the host's turn. A host whose
    /// requests are spaced (`spaced`) gets one task at a time: further tasks would only wait
    /// for their slot and hold workers other hosts could use, so their links are parked
    /// instead, up to `max_parked`; later ones are dropped, and stay seen. A host with parked
    /// links keeps one task too, so none is left behind.
    pub(super) fn next(&mut self, spaced: impl Fn(&Url) -> bool) -> Option<(Url, u32, bool)> {
        while let Some((url, depth)) = self.queue.pop_front() {
            let host = url.host_str().unwrap_or_default().to_owned();
            if self.busy.contains(&host) {
                if !self.park(url, depth, false) {
                    self.count_waiting(&host, false);
                }
                continue;
            }
            self.count_waiting(&host, false);
            let turn = spaced(&url) || self.parked.contains_key(&host);
            if turn {
                self.busy.insert(host);
            }
            return Some((url, depth, turn));
        }
        None
    }

    /// The task for `url` ended; if it held its host's turn, the host's next parked link goes
    /// to the front of the queue.
    pub(super) fn done(&mut self, url: &Url, turn: bool) {
        let host = url.host_str().unwrap_or_default();
        if !turn || !self.busy.remove(host) {
            return;
        }
        let Some(waiting) = self.parked.get_mut(host) else {
            return;
        };
        if let Some(next) = waiting.pop_front() {
            self.parked_len -= 1;
            self.queue.push_front(next);
        }
        if waiting.is_empty() {
            self.parked.remove(host);
        }
    }

    /// Queues or parks `url` and marks `id` seen; false if it was dropped.
    fn enqueue(&mut self, url: Url, depth: u32, id: &str, first: bool) -> bool {
        if self.queue.len() + self.parked_len >= self.max_queued {
            if self.dropped_full == 0 {
                tracing::warn!("frontier full: new links are dropped (MYRIAD_MAX_QUEUED_LINKS)");
            }
            self.dropped_full += 1;
            return false;
        }
        self.seen.insert(id);
        let host = url.host_str().unwrap_or_default().to_owned();
        // A seed for a host with parked links goes to the head of them.
        // One of the host's links is then queued or in flight, and releases the seed when done.
        let queued = if self.busy.contains(&host) || (first && self.parked.contains_key(&host)) {
            self.park(url, depth, first)
        } else if first {
            self.queue.push_front((url, depth));
            true
        } else {
            self.queue.push_back((url, depth));
            true
        };
        if queued {
            self.count_waiting(&host, true);
        }
        queued
    }

    /// Drops every link of `hosts` that waits, queued or parked, in one pass over the queue; a
    /// running fetch is not touched.
    pub(super) fn drop_hosts(&mut self, hosts: &HashSet<String>) {
        if hosts.is_empty() {
            return;
        }
        self.queue
            .retain(|(url, _)| !hosts.contains(url.host_str().unwrap_or_default()));
        for host in hosts {
            if let Some(parked) = self.parked.remove(host) {
                self.parked_len -= parked.len();
            }
            if self.waiting.remove(host).is_some() {
                self.changed.insert(host.clone());
            }
        }
    }

    /// Parks a busy host's link; false if dropped because `max_parked` are waiting. A dropped link stays seen.
    /// A seed (`first`) goes ahead of the parked links and is never dropped here.
    fn park(&mut self, url: Url, depth: u32, first: bool) -> bool {
        let host = url.host_str().unwrap_or_default();
        let waiting = self.parked.entry(host.to_owned()).or_default();
        if first {
            waiting.push_front((url, depth));
        } else if waiting.len() >= self.max_parked {
            self.dropped_parked += 1;
            return false;
        } else {
            waiting.push_back((url, depth));
        }
        self.parked_len += 1;
        true
    }

    /// One more (`up`) or one fewer link of `host` waits.
    fn count_waiting(&mut self, host: &str, up: bool) {
        if up {
            *self.waiting.entry(host.to_owned()).or_default() += 1;
        } else if let Some(count) = self.waiting.get_mut(host) {
            *count -= 1;
            if *count == 0 {
                self.waiting.remove(host);
            }
        }
        if !self.changed.contains(host) {
            self.changed.insert(host.to_owned());
        }
    }
}

/// Canonical page ids as keyed 64-bit hashes, at most `capacity`, the oldest forgotten first.
/// Random keys keep pages from choosing their collisions; 64 bits make one unlikely at a million
/// entries (about 3 in 10^8).
pub(super) struct Seen {
    hasher: RandomState,
    pub(super) ids: HashSet<u64>,
    pub(super) order: VecDeque<u64>,
    capacity: usize,
}

impl Seen {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            hasher: RandomState::new(),
            ids: HashSet::new(),
            order: VecDeque::new(),
            capacity,
        }
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.ids.contains(&self.hasher.hash_one(id))
    }

    pub(super) fn insert(&mut self, id: &str) {
        let hash = self.hasher.hash_one(id);
        if self.ids.insert(hash) {
            self.order.push_back(hash);
        }
        if self.order.len() > self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.ids.remove(&oldest);
        }
    }
}

/// When each host may next be requested. Entries in the past impose no wait, so they are swept
/// whenever the map has doubled since the last sweep; it holds about the hosts requested within
/// the last interval.
#[derive(Default)]
pub(super) struct HostSlots {
    pub(super) next: HashMap<String, Instant>,
    sweep_at: usize,
}

impl HostSlots {
    /// The time a request to `host` may be sent, `interval` after the host's previous one, and
    /// reserves it.
    pub(super) fn reserve(&mut self, host: &str, interval: Duration) -> Instant {
        let now = Instant::now();
        if self.next.len() >= self.sweep_at {
            self.next.retain(|_, next| *next > now);
            self.sweep_at = (2 * self.next.len()).max(1024);
        }
        let at = self
            .next
            .get(host)
            .copied()
            .filter(|next| *next > now)
            .unwrap_or(now);
        // The interval is checked at startup to fit the clock.
        let next = at.checked_add(interval).unwrap_or(at);
        self.next.insert(host.to_owned(), next);
        at
    }
}
