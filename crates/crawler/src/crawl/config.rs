use std::collections::HashSet;
use std::net::IpAddr;
use std::num::{NonZeroU32, NonZeroUsize};
use std::path::PathBuf;
use std::time::Duration;

use common::Language;
use url::Url;

use crate::net::{self, Ranges};

/// The crawler's settings (D0009, D0002); `Default` holds the values for unset
/// variables.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub ip_allowlist: Vec<IpAddr>,
    pub ranges: Ranges,
    /// Response bodies of both crawls together.
    pub bandwidth_kib_per_sec: NonZeroU32,
    /// Zero turns the per-host wait off, unless robots.txt asks for a `Crawl-delay`.
    pub host_interval: Duration,
    /// Cap on a robots.txt `Crawl-delay`, so a hostile file cannot stall a worker for long.
    pub max_crawl_delay: Duration,
    /// Fetches per host, redirect hops, errors and refusals included, robots.txt not. `None`
    /// (`unlimited`) is no limit.
    pub max_pages_per_host: Option<u32>,
    /// The same count over the hosts of one `domain_id`.
    pub max_pages_per_domain: Option<u32>,
    /// The same count for a domain the public crawl has volunteered seeds on and no configured
    /// one; a volunteered URL itself is fetched beyond it. `None` (`unlimited`) is no limit.
    pub max_pages_per_volunteered_domain: Option<u32>,
    /// Link hops from a seed; `None` (`unlimited`) follows links at any depth.
    pub max_depth: Option<u32>,
    /// Domain hops from a seed's domain, a hop being a link to another registrable domain (links
    /// within a domain are free): 0 stays on the seeds' domains, 1 also follows their pages'
    /// links to other domains. `None` (`unlimited`, the default) sets no limit.
    pub max_site_hops: Option<u32>,
    /// Hosts one crawl fetches from; a fetch from a further host is refused, which bounds the
    /// per-host counts behind the page limits and `/status`.
    pub max_hosts: NonZeroUsize,
    /// Links waiting in one crawl's frontier; further links are dropped and counted. A host
    /// with spaced requests may park at most this divided by the crawl's workers.
    pub max_queued_links: NonZeroUsize,
    /// Links one crawl remembers as seen; beyond it the oldest are forgotten and may be fetched
    /// again. Also the public pages the slop counts remember (`blocks::Slop`).
    pub max_seen_links: NonZeroUsize,
    /// Origins whose robots.txt is cached, least recently used dropped first.
    pub robots_cache_origins: NonZeroUsize,
    /// Elements a page may nest, `html` and `body` included; the page ends before the first
    /// element deeper than that, and the rest is not parsed.
    pub max_nesting: NonZeroUsize,
    /// `MYRIAD_CRAWL_PDF`: off skips `application/pdf` like any other non-HTML type (not read, not
    /// parsed, not an error) and never sets up the parse slot.
    pub crawl_pdf: bool,
    /// `MYRIAD_MAX_PDF_BYTES`: a PDF response above this is skipped; HTML keeps `MAX_PAGE_BYTES`.
    pub max_pdf_bytes: NonZeroUsize,
    /// `MYRIAD_PDF_PARSE_SECS`: time one PDF gets to be parsed, after its download; a slower one
    /// is skipped.
    pub pdf_timeout: Duration,
    pub server_timeout: Duration,
    pub fetch_timeout: Duration,
    pub public_workers: NonZeroUsize,
    pub private_workers: NonZeroUsize,
    /// Domain ids (D0001) fetched in both scopes; empty allows every domain.
    pub allow_domains: HashSet<String>,
    /// Domain ids never fetched; wins over the allow list.
    pub deny_domains: HashSet<String>,
    /// Languages ingested, `None` for other and undetected ones; empty ingests every language.
    pub languages: Vec<Option<Language>>,
    /// Ingest pages that pass a re-fetch check into the public index.
    pub enrich_from_peers: bool,
    /// Sent with every fetch of both scopes, robots.txt and re-fetch checks included.
    pub user_agent: String,
    /// Accept any server certificate in both crawls, robots.txt, redirects and re-fetch checks
    /// included: no chain and no name verification.
    pub accept_unverified_tls: bool,
    /// `MYRIAD_REVISIT_INTERVAL_S`: the public crawl never finishes and fetches a page again once
    /// its last fetch is older than this (D0028); `None` lets the crawl finish.
    pub revisit_interval: Option<Duration>,
    /// The seed scan of `ranges.scan` (D0030): `MYRIAD_SCAN_PORTS`, probes per second
    /// (`MYRIAD_SCAN_RATE`) and the time between passes (`MYRIAD_SCAN_INTERVAL_S`).
    pub scan_ports: Vec<u16>,
    pub scan_rate: NonZeroU32,
    pub scan_interval: Duration,
    /// `POST /seeds` adds seeds to the public crawl, which then waits for them rather than
    /// finishing. Off in `Default`; `settings::config` turns it on.
    pub accept_volunteers: bool,
    /// `MYRIAD_DATA_DIR`: holds `volunteered-seeds.txt`; without it volunteered seeds are not kept.
    pub data_dir: Option<PathBuf>,
    /// `MYRIAD_MAX_VOLUNTEERED_SEEDS`: volunteered seeds kept in all; further ones get a 503.
    pub max_volunteered: NonZeroUsize,
    /// `MYRIAD_SHARED_SEEDS`: seeds offered to the high-trust peers' split (D0033); the public
    /// crawl takes only those of its share, which the engine names.
    pub shared_seeds: Vec<url::Url>,
    /// `MYRIAD_SHARE_MAX_INDEX_PAGES`: the index size the offer announces; nothing enforces it.
    pub share_max_index_pages: Option<u64>,
    /// Waits before each retry of a bare host seed that nothing answered; no variable, so tests
    /// can shorten them.
    pub seed_retry_delays: Vec<Duration>,
    /// `MYRIAD_CLASSIFIER`: a program that labels public HTML pages (`classify`).
    pub classifier: Option<PathBuf>,
    /// `MYRIAD_FILTERS_MAINTAINER_URL` and `MYRIAD_CLASSIFIER_TOKEN_FILE`: where the labels go.
    pub label_sink: Option<(String, PathBuf)>,
    /// `MYRIAD_CONTAINED_SEEDS`: public seeds whose hosts are crawled in full, but whose pages lead
    /// to no other host.
    pub contained_seeds: Vec<Url>,
    /// `MYRIAD_NOFOLLOW_FILTERS`: a page of one of these filters has only its parent folders
    /// queued instead of its links.
    pub nofollow_filters: Vec<String>,
    /// Time between two writes of a crawl's saved state (`crawl-state-*.json` in `data_dir`);
    /// no variable, so tests can shorten it.
    pub state_save_interval: Duration,
    /// Fetch times a crawl saves, the newest; no variable.
    pub max_saved_fetched: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            ip_allowlist: Vec::new(),
            ranges: Ranges::default(),
            // About 2 Mbit/s for the whole crawler.
            bandwidth_kib_per_sec: NonZeroU32::new(256).expect("not zero"),
            // The plan's rate for live Wikipedia hosts.
            host_interval: Duration::from_secs(1),
            max_crawl_delay: Duration::from_secs(60),
            // Real-web bounds: the host limit only ends traps such as endless calendars, a domain
            // is crawled in depth unless it was volunteered, and five hops from a seed.
            max_pages_per_host: Some(50_000),
            max_pages_per_domain: None,
            max_pages_per_volunteered_domain: Some(500),
            max_depth: Some(5),
            max_site_hops: None,
            max_hosts: NonZeroUsize::new(100_000).expect("not zero"),
            max_queued_links: NonZeroUsize::new(100_000).expect("not zero"),
            max_seen_links: NonZeroUsize::new(1_000_000).expect("not zero"),
            robots_cache_origins: NonZeroUsize::new(1_000).expect("not zero"),
            max_nesting: NonZeroUsize::new(512).expect("not zero"),
            crawl_pdf: true,
            // Parsing takes several times the file's size in memory, and one PDF at a time on a Pi 3.
            max_pdf_bytes: NonZeroUsize::new(6 * 1024 * 1024).expect("not zero"),
            pdf_timeout: Duration::from_secs(30),
            server_timeout: Duration::from_secs(60),
            fetch_timeout: Duration::from_secs(90),
            public_workers: NonZeroUsize::new(8).expect("not zero"),
            // The operator's own network, where routers and printers are easily overloaded.
            private_workers: NonZeroUsize::MIN,
            allow_domains: HashSet::new(),
            deny_domains: HashSet::new(),
            languages: Vec::new(),
            enrich_from_peers: false,
            user_agent: net::USER_AGENT.to_owned(),
            accept_unverified_tls: false,
            revisit_interval: None,
            scan_ports: vec![80, 443],
            scan_rate: NonZeroU32::new(20).expect("not zero"),
            // Hosts appear during a congress.
            scan_interval: Duration::from_secs(6 * 60 * 60),
            accept_volunteers: false,
            data_dir: None,
            max_volunteered: NonZeroUsize::new(10_000).expect("not zero"),
            shared_seeds: Vec::new(),
            share_max_index_pages: None,
            classifier: None,
            label_sink: None,
            nofollow_filters: Vec::new(),
            contained_seeds: Vec::new(),
            seed_retry_delays: super::host_seed::RETRY_DELAYS.to_vec(),
            state_save_interval: super::state::SAVE_INTERVAL,
            max_saved_fetched: super::state::MAX_SAVED_FETCHED,
        }
    }
}
