use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::{Duration, Instant};

use url::Url;

use common::bloom::Bloom;

use super::Config;
use super::queue::{Queue, Rank};
use super::urls::domain_key;

/// One crawl's links waiting to be fetched, with their depth, and the links already queued.
pub(super) struct Frontier {
    pub(super) queue: Queue,
    max_queued: usize,
    /// The `useful` filter as of now; a link keeps the place it was queued at.
    pub(super) useful: Option<Arc<Bloom>>,
    pub(super) seen: Seen,
    /// Hosts whose pages lead to no other host: those of the contained seeds.
    pub(super) contained: HashSet<String>,
    /// Each contained seed that redirected to another host, with that host, which is contained too.
    pub(super) moved: Vec<(String, String)>,
    /// Canonical ids of waiting or running links that only a submitted page leads to, and of the
    /// pages fetched as such. Finding one any other way takes it out (D0118).
    followed: HashSet<String>,
    pub(super) followed_done: HashSet<String>,
    /// Pages held in `followed_done`; as many as the saved state keeps fetch times.
    max_followed: usize,
    /// New links not queued because the frontier was full.
    pub(super) dropped_full: u64,
    /// Links of a busy host dropped beyond `max_parked`.
    pub(super) dropped_parked: u64,
    /// How much of the two drop counts the crawl has logged.
    pub(super) logged_full: u64,
    pub(super) logged_parked: u64,
    /// Hosts with a fetch task that holds the host's turn, and their links waiting for it.
    busy: HashSet<String>,
    /// Each with its depth and whether it is a seed; seeds first, then by depth.
    parked: HashMap<String, VecDeque<(Url, u32, bool)>>,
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
            queue: Queue::default(),
            max_queued,
            useful: None,
            seen: Seen::new(config.max_seen_links.get()),
            contained: HashSet::new(),
            moved: Vec::new(),
            followed: HashSet::new(),
            followed_done: HashSet::new(),
            max_followed: config.max_saved_fetched,
            dropped_full: 0,
            dropped_parked: 0,
            logged_full: 0,
            logged_parked: 0,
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
            .map(|(url, depth)| (url, *depth))
            .chain(parked.map(|(url, depth, _)| (url, *depth)))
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
        self.unfollow(&url);
        self.push_reached(url, depth, domain, hops, false);
    }

    /// `push_hopped` for a link that a submitted page leads to; a link already known stays as it is.
    pub(super) fn push_followed(&mut self, url: Url, depth: u32, domain: &str, hops: u32) {
        let Ok(id) = common::canonical_page_id(url.as_str()) else {
            return;
        };
        if !self.seen.contains(&id) && self.push_reached(url, depth, domain, hops, false) {
            self.followed.insert(id);
        }
    }

    /// `push_seed` for a submitted page, whose links are then followed ones.
    pub(super) fn push_submitted(&mut self, url: Url, domain: &str) {
        let Ok(id) = common::canonical_page_id(url.as_str()) else {
            return;
        };
        if !self.seen.contains(&id) && self.push_reached(url, 0, domain, 0, true) {
            self.followed.insert(id);
        }
    }

    /// A link found without a submission: it loses the volunteered budget, and a page already
    /// fetched under it is forgotten, so that it is read again and its links lose it too. Returns
    /// whether it was such a page.
    pub(super) fn unfollow(&mut self, url: &Url) -> bool {
        if self.followed.is_empty() && self.followed_done.is_empty() {
            return false;
        }
        let Ok(id) = common::canonical_page_id(url.as_str()) else {
            return false;
        };
        self.followed.remove(&id);
        let read = self.followed_done.remove(&id);
        if read {
            self.seen.remove(&id);
        }
        read
    }

    /// Remembers a page read as one only a submission leads to.
    pub(super) fn remember_followed(&mut self, id: String) {
        if self.followed_done.len() < self.max_followed {
            self.followed_done.insert(id);
        }
    }

    pub(super) fn is_followed(&self, url: &Url) -> bool {
        common::canonical_page_id(url.as_str()).is_ok_and(|id| self.followed.contains(&id))
    }

    /// Ends the wait of a fetched link and returns whether it was still a followed one; a
    /// followed page that was read (`page`) is remembered.
    pub(super) fn finish_followed(&mut self, url: &Url, page: bool) -> bool {
        let Ok(id) = common::canonical_page_id(url.as_str()) else {
            return false;
        };
        let followed = self.followed.remove(&id);
        if followed && page {
            self.remember_followed(id);
        }
        followed
    }

    /// Queues a seed found during the crawl ahead of all waiting links, so a submitted page is fetched next.
    /// Of several seeds, the last one added goes first.
    pub(super) fn push_seed(&mut self, url: Url, domain: &str) {
        self.unfollow(&url);
        self.push_reached(url, 0, domain, 0, true);
    }

    /// Returns whether the link was queued or parked.
    fn push_reached(&mut self, url: Url, depth: u32, domain: &str, hops: u32, first: bool) -> bool {
        if self.max_hops.is_none() {
            // Domain hops are not counted without a limit, so depth alone orders the links.
            let rank = self.rank(&url, 0, depth);
            return self.push_unseen(url, rank, first);
        }
        let known = self.hops.contains_key(domain);
        if !known && self.hops.len() >= self.max_domains {
            self.dropped_full += 1;
            return false;
        }
        let nearest = self.hops.get(domain).map_or(hops, |known| hops.min(*known));
        let rank = self.rank(&url, nearest, depth);
        let queued = self.push_unseen(url, rank, first);
        if queued || known {
            self.reach(domain, hops);
        }
        queued
    }

    /// Queues a link without a domain hop count, for tests.
    #[cfg(test)]
    pub(super) fn push(&mut self, url: Url, depth: u32) -> bool {
        let rank = self.rank(&url, 0, depth);
        self.push_unseen(url, rank, false)
    }

    /// Where a link to `url` belongs in the queue.
    fn rank(&self, url: &Url, hops: u32, depth: u32) -> Rank {
        let useful = self.useful.as_ref().is_some_and(|useful| {
            url.host_str()
                .and_then(|host| common::domain_id(host).ok())
                .is_some_and(|domain| useful.contains(&format!("domain:{domain}")))
        });
        (hops, depth, !useful)
    }

    /// Queues or parks a link not seen before and returns whether it did; a busy host's links are parked at once.
    /// A link dropped for a full frontier is not marked as seen, so a later page can queue it again.
    fn push_unseen(&mut self, url: Url, rank: Rank, first: bool) -> bool {
        let Ok(id) = common::canonical_page_id(url.as_str()) else {
            return false;
        };
        if self.seen.contains(&id) {
            return false;
        }
        self.enqueue(url, rank, &id, first)
    }

    /// Queues a page of the index for its revisit, at depth 0, seen or not. `None` if the
    /// frontier is full or the page's host has its share parked; else whether the page is new
    /// to this crawl, which decides whether its fetch counts toward the page limits.
    pub(super) fn push_revisit(&mut self, url: Url) -> Option<bool> {
        let id = common::canonical_page_id(url.as_str()).ok()?;
        let new = !self.seen.contains(&id);
        let domain = domain_key(url.host_str().unwrap_or_default());
        if let Some(max) = self.max_hops
            && !self.hops.contains_key(&domain)
        {
            if self.hops.len() >= self.max_domains {
                return None;
            }
            self.hops.insert(domain.clone(), max);
        }
        let rank = self.rank(&url, self.hops_of(&domain), 0);
        let queued = self.enqueue(url, rank, &id, false);
        // A revisit of a page only a submission leads to is still one.
        if queued && self.followed_done.contains(&id) {
            self.followed.insert(id);
        }
        queued.then_some(new)
    }

    /// The next link to fetch, and whether its task holds the host's turn. A host whose
    /// requests are spaced (`spaced`) gets one task at a time: further tasks would only wait
    /// for their slot and hold workers other hosts could use, so their links are parked
    /// instead, up to `max_parked`; later ones are dropped, and stay seen. A host with parked
    /// links keeps one task too, so none is left behind.
    pub(super) fn next(&mut self, spaced: impl Fn(&Url) -> bool) -> Option<(Url, u32, bool)> {
        while let Some((url, depth, seed)) = self.queue.pop_front() {
            let host = url.host_str().unwrap_or_default().to_owned();
            if self.busy.contains(&host) {
                // Seeds come up newest first, so each parks behind the seeds parked before it.
                if !self.park(url, depth, seed, false) {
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
    /// back into the queue at its rank, where the other hosts of that rank get their turns first.
    pub(super) fn done(&mut self, url: &Url, turn: bool) {
        let host = url.host_str().unwrap_or_default();
        if !turn || !self.busy.remove(host) {
            return;
        }
        let Some(waiting) = self.parked.get_mut(host) else {
            return;
        };
        let next = waiting.pop_front();
        if waiting.is_empty() {
            self.parked.remove(host);
        }
        if let Some((url, depth, seed)) = next {
            self.parked_len -= 1;
            if seed {
                self.queue.push_front(url, depth);
            } else {
                let rank = self.rank(&url, self.hops_of(&domain_key(host)), depth);
                self.queue.push_head(rank, url, depth);
            }
        }
    }

    /// Queues or parks `url` and marks `id` seen; false if it was dropped.
    fn enqueue(&mut self, url: Url, rank: Rank, id: &str, first: bool) -> bool {
        let (_, depth, _) = rank;
        if self.queue.len() + self.parked_len >= self.max_queued {
            if self.dropped_full == 0 {
                tracing::warn!("frontier full: links are dropped (MYRIAD_MAX_QUEUED_LINKS)");
            }
            self.dropped_full += 1;
            // A nearer link takes the place of a farther one.
            let Some((evicted, _)) = self.queue.evict_beyond(rank) else {
                return false;
            };
            if let Ok(id) = common::canonical_page_id(evicted.as_str()) {
                self.seen.remove(&id);
                self.followed.remove(&id);
            }
            self.count_waiting(evicted.host_str().unwrap_or_default(), false);
        }
        self.seen.insert(id);
        let host = url.host_str().unwrap_or_default().to_owned();
        // A seed for a busy host goes to the head of its parked links.
        let queued = if self.busy.contains(&host) {
            self.park(url, depth, first, true)
        } else if first {
            self.queue.push_front(url, depth);
            true
        } else {
            self.queue.push(rank, url, depth);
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
        self.queue.drop_hosts(hosts);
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
    /// A seed goes ahead of the parked links, the `newest` ahead of other seeds too, and is never dropped here.
    fn park(&mut self, url: Url, depth: u32, seed: bool, newest: bool) -> bool {
        let host = url.host_str().unwrap_or_default();
        let waiting = self.parked.entry(host.to_owned()).or_default();
        if seed {
            let at = if newest {
                0
            } else {
                waiting.partition_point(|(.., seed)| *seed)
            };
            waiting.insert(at, (url, depth, true));
        } else if waiting.len() >= self.max_parked {
            self.dropped_parked += 1;
            return false;
        } else {
            let at = waiting.partition_point(|(_, other, seed)| *seed || *other <= depth);
            waiting.insert(at, (url, depth, false));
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

    /// Forgets `id`, so it can be queued again; its place in the age order stays until it ages out.
    pub(super) fn remove(&mut self, id: &str) {
        self.ids.remove(&self.hasher.hash_one(id));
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
