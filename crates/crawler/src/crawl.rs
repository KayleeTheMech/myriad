//! The crawl: frontier, redirects, robots.txt, per-host politeness, crawl limits, time limits,
//! the global bandwidth limit, crawl preferences, posting pages to the index route of their scope,
//! and the re-fetch check of peer results.

mod activity;
mod blocks;
mod classify;
mod config;
mod counts;
mod fetch;
mod frontier;
mod host_seed;
mod ingest;
mod page;
mod queue;
mod rdns;
mod revisit;
mod robots;
mod run;
mod scan;
mod share;
mod state;
#[cfg(test)]
mod tests;
mod urls;
mod verify;
mod volunteer;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use governor::{DefaultDirectRateLimiter, Quota, RateLimiter};
use tokio::sync::{Notify, Semaphore};
use url::Url;

use common::bloom::Bloom;
use common::{
    CrawlStatus, DomainCounts, DomainOrigin, FetchErrors, STATUS_DOMAINS, ScanStatus, ScopeStatus,
};

use self::activity::Activity;
use self::blocks::Slop;
#[cfg(test)]
use self::counts::unix_now;
use self::counts::{Counts, scope_status};
use self::frontier::HostSlots;
#[cfg(test)]
use self::frontier::{Frontier, Seen};
#[cfg(test)]
use self::ingest::{MAX_META_JSON_BYTES, MAX_TEXT_JSON_BYTES, json_capped};
#[cfg(test)]
use self::revisit::Revisits;
use self::robots::RobotsCache;
#[cfg(test)]
use self::urls::crawlable;
use self::volunteer::Volunteers;
use crate::net::{self, RefusalCounts, Scope};

pub use self::config::Config;
pub(crate) use self::volunteer::Refusal as VolunteerRefusal;
pub(crate) use self::volunteer::check_startup as check_volunteered_file;

/// Bandwidth is counted in KiB of response bodies.
pub const KIB: usize = 1024;
/// Pages above this are skipped, which bounds memory per worker on a Pi.
pub const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;
/// RFC 9309 asks to follow at least five redirects for robots.txt; pages use the same limit.
const MAX_REDIRECTS: usize = 5;
/// The URL limit of the sitemaps protocol; stops paths that grow through relative links.
const MAX_URL_BYTES: usize = 2048;

/// Longest request to the node's own index. An ingest that fills the commit batch waits for the
/// commit (fsync, new segment, merges) and for the writer lock behind another commit, which takes
/// seconds on a Pi; this is far above that. It is also above the 90 s at which `/health` reports a
/// stalled crawler at the defaults (D0010), so a hung index is seen before the request ends.
const INDEX_TIMEOUT: Duration = Duration::from_secs(120);

use common::client::internal as index_client;

pub struct Crawler {
    public: reqwest::Client,
    private: reqwest::Client,
    /// Refusals of each scope's address check, its resolver's included.
    public_refused: Arc<RefusalCounts>,
    private_refused: Arc<RefusalCounts>,
    index: reqwest::Client,
    index_url: String,
    config: Config,
    /// One cell per KiB; burst is one second of the cap.
    bandwidth: DefaultDirectRateLimiter,
    /// Keyed by host name, so all ports and schemes of a host share one interval.
    hosts: Mutex<HostSlots>,
    robots: Mutex<RobotsCache>,
    counts: Mutex<Counts>,
    /// `MYRIAD_MAX_HOSTS` was reached and logged.
    hosts_full_logged: AtomicBool,
    activity: Activity,
    /// Block releases from the engine by filter (D0053); empty without
    /// `MYRIAD_ENGINE_URL`.
    blocks: RwLock<Arc<HashMap<String, Arc<Bloom>>>>,
    /// The engine's `useful` label release, whose domains' links are fetched first.
    useful: RwLock<Option<Arc<Bloom>>>,
    /// The releases of `MYRIAD_NOFOLLOW_FILTERS` the engine holds.
    nofollow: RwLock<Vec<Arc<Bloom>>>,
    /// The running classifier program; its lock gives it one page at a time.
    classifier: tokio::sync::Mutex<Option<classify::Running>>,
    slop: Mutex<Slop>,
    /// Wakes `sync_index` when `slop` has something for the index.
    sync: Notify,
    /// Seeds the scan found for the public crawl, and its wake-up.
    found: Mutex<Vec<Url>>,
    found_any: Notify,
    /// The URLs volunteered through `POST /seeds`, and the host names the public resolver lifts
    /// over the allow ranges for them.
    volunteers: Mutex<Volunteers>,
    volunteered_hosts: Arc<RwLock<HashSet<String>>>,
    /// The registrable domains of those hosts, which `/status` shows as volunteered.
    volunteered_domains: RwLock<HashSet<String>>,
    /// Hosts whose last volunteered seed was removed, for the public crawl to drop from its
    /// frontier; woken through `found_any`.
    stopped_hosts: Mutex<Vec<String>>,
    /// The share of `MYRIAD_SHARED_SEEDS` the engine last named (D0033).
    share: Mutex<share::Share>,
    /// Lets one PDF at a time be downloaded, parsed and indexed, which bounds a Pi's memory;
    /// `None` without `MYRIAD_CRAWL_PDF`.
    pdf_slot: Option<Arc<Semaphore>>,
    /// What the crawls keep across restarts, and the wake-up of the task that writes it.
    state: Mutex<state::StateStore>,
    state_wake: Notify,
}

impl Crawler {
    pub fn new(index_url: &str, mut config: Config) -> Self {
        config.ip_allowlist = config
            .ip_allowlist
            .iter()
            .map(|ip| ip.to_canonical())
            .collect();
        let public_refused = Arc::new(RefusalCounts::default());
        let private_refused = Arc::new(RefusalCounts::default());
        let volunteered_hosts = Arc::<RwLock<HashSet<String>>>::default();
        let crawler = Self {
            public: net::client_with(
                Scope::Public,
                &config.ranges,
                Arc::clone(&volunteered_hosts),
                Arc::clone(&public_refused),
                &config.user_agent,
                config.accept_unverified_tls,
            ),
            private: net::client(
                Scope::Private,
                &config.ranges,
                Arc::clone(&private_refused),
                &config.user_agent,
                config.accept_unverified_tls,
            ),
            public_refused,
            private_refused,
            index: index_client(INDEX_TIMEOUT),
            index_url: index_url.trim_end_matches('/').to_owned(),
            bandwidth: RateLimiter::direct(Quota::per_second(config.bandwidth_kib_per_sec)),
            hosts: Mutex::default(),
            robots: Mutex::new(RobotsCache::new(config.robots_cache_origins)),
            counts: Mutex::new(Counts {
                status: CrawlStatus {
                    scan: (!config.ranges.scan.is_empty()).then(ScanStatus::default),
                    ..CrawlStatus::default()
                },
                ..Counts::default()
            }),
            hosts_full_logged: AtomicBool::new(false),
            activity: Activity::default(),
            blocks: RwLock::default(),
            useful: RwLock::default(),
            nofollow: RwLock::default(),
            classifier: tokio::sync::Mutex::default(),
            slop: Mutex::new(Slop::new(config.max_seen_links.get())),
            sync: Notify::new(),
            found: Mutex::default(),
            found_any: Notify::new(),
            volunteers: Mutex::default(),
            volunteered_hosts,
            volunteered_domains: RwLock::default(),
            stopped_hosts: Mutex::default(),
            share: Mutex::default(),
            pdf_slot: config.crawl_pdf.then(|| Arc::new(Semaphore::new(1))),
            state: Mutex::default(),
            state_wake: Notify::new(),
            config,
        };
        crawler.load_volunteered();
        crawler.load_state();
        crawler
    }

    /// The counts of `GET /status`. Lists the hosts with a fetch and, in the public crawl, those
    /// with blocked pages; `queued` is filled for listed hosts only. A host whose links only wait
    /// in the frontier is left out, so the response stays bounded by `MYRIAD_MAX_HOSTS` and the
    /// slop host bound rather than by `MYRIAD_MAX_QUEUED_LINKS`.
    pub fn status(&self) -> CrawlStatus {
        let mut status = self.counts.lock().unwrap().status.clone();
        // A page or domain a block release holds by now stays off the recent list, however late
        // the block came: the display shows it on a public monitor.
        status
            .public
            .recent
            .retain(|page| Url::parse(&page.url).is_ok_and(|url| self.blocked(&url).is_none()));
        let (blocked, events) = self.block_status();
        for (host, blocked) in blocked {
            status.public.hosts.entry(host).or_default().blocked =
                u32::try_from(blocked).unwrap_or(u32::MAX);
        }
        {
            let mut counts = self.counts.lock().unwrap();
            let now = Instant::now();
            for scope in [Scope::Public, Scope::Private] {
                let scope_status = scope_status(&mut status, scope);
                for (host, host_counts) in &mut scope_status.hosts {
                    if let Some(&queued) = counts.queued.get(&(scope, host.clone())) {
                        host_counts.queued = queued;
                    }
                }
                scope_status.pages_per_minute = counts.per_minute(scope, now);
            }
        }
        self.sum_domains(&mut status.public);
        status.events = events;
        status.public.refused = self.public_refused.get();
        status.private.refused = self.private_refused.get();
        status.accept_unverified_tls = self.config.accept_unverified_tls;
        status.volunteered = self.volunteered_counts();
        status.disk_free_bytes = self
            .config
            .data_dir
            .as_deref()
            .and_then(common::disk::free_bytes);
        status
    }

    /// Fills the public status' domain counts from its hosts. The fetch workers share the counts
    /// lock, so it is not held while the hosts are walked.
    fn sum_domains(&self, public: &mut ScopeStatus) {
        let seeds = self.counts.lock().unwrap().seed_domains.clone();
        let volunteered = self.volunteered_domains.read().unwrap().clone();
        let mut domains: HashMap<String, DomainCounts> = HashMap::new();
        for (host, host_counts) in &public.hosts {
            let sum = domains.entry(self::urls::domain_key(host)).or_default();
            sum.fetched = sum.fetched.saturating_add(host_counts.fetched);
            sum.ingested = sum.ingested.saturating_add(host_counts.ingested);
        }
        public.domain_count = u32::try_from(domains.len()).unwrap_or(u32::MAX);
        let mut domains: Vec<(String, DomainCounts)> = domains.into_iter().collect();
        for (domain, sum) in &mut domains {
            sum.origin = if seeds.contains(domain) {
                DomainOrigin::Seed
            } else if volunteered.contains(domain) {
                DomainOrigin::Volunteered
            } else {
                DomainOrigin::Outside
            };
            if sum.origin != DomainOrigin::Outside {
                public.seed_fetched += u64::from(sum.fetched);
            }
        }
        domains.sort_by(|a, b| b.1.fetched.cmp(&a.1.fetched).then_with(|| a.0.cmp(&b.0)));
        domains.truncate(STATUS_DOMAINS);
        public.domains = domains.into_iter().collect();
    }

    /// Counts one fetch error of `scope` under the reason `counter` picks.
    fn count_error(&self, scope: Scope, counter: impl FnOnce(&mut FetchErrors) -> &mut u32) {
        let mut counts = self.counts.lock().unwrap();
        let count = counter(&mut scope_status(&mut counts.status, scope).fetch_errors);
        *count = count.saturating_add(1);
    }

    /// Counts `bytes` of a response, head or body, as the bandwidth limit does.
    fn count_bytes(&self, scope: Scope, bytes: usize) {
        let mut counts = self.counts.lock().unwrap();
        let total = &mut scope_status(&mut counts.status, scope).bytes_fetched;
        *total = total.saturating_add(bytes as u64);
    }

    /// `net::check_url` with the crawler's settings, counting refusals for `/status`.
    fn check_url(&self, url: &Url, scope: Scope) -> Result<(), net::Refused> {
        let refused = match scope {
            Scope::Public => &self.public_refused,
            Scope::Private => &self.private_refused,
        };
        let config = &self.config;
        net::check_url(url, scope, &config.ip_allowlist, &config.ranges, refused)
    }
}
