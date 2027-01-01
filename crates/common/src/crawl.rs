//! The crawler's `GET /status` and the activity its `/health` reports.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::releases::FilterEvent;
use crate::wire::is_false;

/// Whether the crawler is still making progress (D0010).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrawlerActivity {
    /// Seconds since the last activity; `None` before the first.
    pub last_activity_secs: Option<u64>,
    /// Tasks past their first request and before their last step, not counting time spent in
    /// the per-host interval or the bandwidth limit.
    pub in_flight: u32,
    /// Fetch tasks that ended in a panic since start.
    pub panicked: u32,
}

/// Response of the crawler's `GET /status` (D0009).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrawlStatus {
    pub public: ScopeStatus,
    pub private: ScopeStatus,
    /// The latest block events of the public crawl, oldest first, at most
    /// [`FILTER_EVENTS`](crate::FILTER_EVENTS) (D0017). Block filters never apply to the private
    /// crawl, so no private URL is among them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<FilterEvent>,
    /// `MYRIAD_ACCEPT_UNVERIFIED_TLS` is on (D0031).
    #[serde(default, skip_serializing_if = "is_false")]
    pub accept_unverified_tls: bool,
    /// The seed scan of `MYRIAD_SCAN_CIDRS`; absent when no scan is configured (D0030).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan: Option<ScanStatus>,
    /// Sites volunteered through `POST /seeds`; absent from older crawlers.
    #[serde(default)]
    pub volunteered: VolunteeredCounts,
    /// Free bytes of the file system holding the crawler's data directory; absent without one or
    /// when unreadable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_free_bytes: Option<u64>,
}

/// How many volunteered seeds the crawler holds, and how many of them wait for the public crawl
/// to take them up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolunteeredCounts {
    pub total: u32,
    pub queued: u32,
}

/// One volunteered seed in the crawler's `GET /seeds`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolunteeredSeed {
    pub url: String,
    /// Unix seconds; `None` for a seed saved before the time was recorded.
    #[serde(default)]
    pub added: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeStatus {
    /// The scope's crawl has ended; also true for a scope without seeds. Never true while
    /// revisits are on (`MYRIAD_REVISIT_INTERVAL_S`).
    pub finished: bool,
    /// By host name, lowercase and without port.
    pub hosts: BTreeMap<String, HostCounts>,
    /// Hosts the address check refused, by reason (D0019).
    #[serde(default)]
    pub refused: Refusals,
    /// Unix seconds the scope's crawl started; absent for a scope without seeds (D0086).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    /// Pages ingested within the last 60 seconds.
    #[serde(default)]
    pub pages_per_minute: u32,
    /// Response bodies fetched, in bytes, as the bandwidth limit counts them.
    #[serde(default)]
    pub bytes_fetched: u64,
    #[serde(default)]
    pub fetch_errors: FetchErrors,
    /// The last pages ingested, oldest first, at most [`RECENT_PAGES`]; public crawl only (the
    /// private scope's stays empty, D0088).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<RecentPage>,
    /// The crawl revisits pages instead of finishing (D0028).
    #[serde(default, skip_serializing_if = "is_false")]
    pub revisiting: bool,
    /// Unix seconds the oldest indexed page becomes due for its revisit; absent while not
    /// revisiting or while nothing is indexed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_revisit_at: Option<u64>,
    /// The listed hosts' counts by registrable domain, the most fetched
    /// [`STATUS_DOMAINS`](crate::STATUS_DOMAINS) domains; public crawl only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub domains: BTreeMap<String, DomainCounts>,
    /// All domains of the listed hosts, and the fetches on those of a configured or volunteered
    /// seed, the ones cut from `domains` included.
    #[serde(default)]
    pub domain_count: u32,
    #[serde(default)]
    pub seed_fetched: u64,
    /// Links the frontier had no room for since start.
    #[serde(default)]
    pub dropped: DroppedLinks,
}

/// Domains the crawler's `/status` lists at most, which bounds its size on a large crawl.
pub const STATUS_DOMAINS: usize = 200;

/// One registrable domain in `ScopeStatus::domains`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainCounts {
    pub fetched: u32,
    pub ingested: u32,
    #[serde(default)]
    pub origin: DomainOrigin,
}

/// Why the crawl is on a domain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DomainOrigin {
    /// The domain of a configured seed, `MYRIAD_SEEDS` or `MYRIAD_SHARED_SEEDS`.
    Seed,
    /// The domain of a volunteered seed and of no configured one.
    Volunteered,
    /// Reached through links only.
    #[default]
    Outside,
}

/// Times a link was dropped from a crawl's frontier; a link found again can be dropped again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DroppedLinks {
    /// `MYRIAD_MAX_QUEUED_LINKS` links, or `MYRIAD_MAX_SEEN_LINKS` domains, were held.
    pub queue_full: u64,
    /// A host with spaced requests had its share of the frontier waiting.
    pub host_share: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostCounts {
    /// Fetches as counted by `MYRIAD_MAX_PAGES_PER_HOST`: redirect hops, errors and refusals
    /// included, robots.txt not.
    pub fetched: u32,
    /// Pages the index accepted.
    pub ingested: u32,
    /// Pages a block filter holds: refused before their fetch or ingest, or purged after a release.
    #[serde(default)]
    pub blocked: u32,
    /// Links of the host waiting in the frontier.
    #[serde(default)]
    pub queued: u32,
}

/// Refusals of the crawler's address check (`crates/crawler/src/net.rs`, D0019), by reason.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusals {
    /// Outside the crawl's scope (D0002): for the public crawl a private, loopback,
    /// link-local or unroutable address outside the local ranges; for the private crawl a public
    /// one.
    pub private: u32,
    /// Outside the allow ranges, when some are set.
    pub not_allowed: u32,
    /// Inside a deny range.
    pub denied: u32,
}

/// Fetches that failed, by reason (D0086). A refusal of the address check is not a
/// fetch error; it counts in [`Refusals`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchErrors {
    pub timeout: u32,
    pub connect: u32,
    /// A certificate the crawler could not verify, or another TLS failure.
    pub tls: u32,
    /// An HTTP status the crawler does not index (4xx, 5xx).
    pub status: u32,
    /// A body over the size cap.
    pub too_large: u32,
    /// robots.txt could not be fetched, so the host was not crawled.
    pub robots: u32,
    /// Anything else (a broken body, a bad redirect).
    pub other: u32,
}

/// Bound of [`ScopeStatus::recent`].
pub const RECENT_PAGES: usize = 20;

/// One of the last pages a crawl ingested (D0088, D0086).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentPage {
    pub url: String,
    pub title: String,
    /// Unix seconds of the ingest.
    pub at: u64,
}

/// The seed scan in the crawler's `GET /status` (D0030).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanStatus {
    /// Address and port pairs probed in the current or last pass.
    pub probed: u64,
    /// Open ports found, all passes.
    pub open_ports: u64,
    /// Hosts added to the crawl as seeds, all passes.
    pub hosts_added: u64,
    /// Unix seconds the current or last pass started; absent before the first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    /// Unix seconds the next pass starts; absent while a pass runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<u64>,
}
