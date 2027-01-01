use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use url::Url;

use common::{CrawlStatus, ScopeStatus};

use crate::net::Scope;

/// The window of `ScopeStatus::pages_per_minute`.
const RATE_WINDOW: Duration = Duration::from_secs(60);
/// Characters of a title in `ScopeStatus::recent`; the display shows one line of it.
pub(super) const RECENT_TITLE_CHARS: usize = 200;

/// Fetch counts, checked against the page limits and reported by `GET /status`.
#[derive(Default)]
pub(super) struct Counts {
    pub(super) status: CrawlStatus,
    pub(super) domains: HashMap<(Scope, String), u32>,
    /// Domains of the public crawl's configured seeds.
    pub(super) seed_domains: HashSet<String>,
    /// Fetches per domain of submitted pages and of links only they lead to, which the
    /// volunteered budget counts.
    pub(super) followed: HashMap<String, u32>,
    /// Links waiting in each crawl's frontier by host, as last published; kept apart from
    /// `status`, whose hosts are bounded by `MYRIAD_MAX_HOSTS` fetched ones.
    pub(super) queued: HashMap<(Scope, String), u32>,
    /// URLs each crawl did not fetch for a page, domain or host limit; logged once at its end.
    pub(super) limited: HashMap<Scope, u64>,
    /// When each crawl ingested its pages of the last minute, oldest first.
    pub(super) ingests: HashMap<Scope, VecDeque<Instant>>,
}

impl Counts {
    /// Records an ingest of `scope` at `now`, and for the public crawl the page among the
    /// recent ones.
    pub(super) fn ingested(&mut self, scope: Scope, now: Instant, url: &Url, title: &str) {
        let times = self.ingests.entry(scope).or_default();
        times.push_back(now);
        prune(times, now);
        if scope == Scope::Public {
            let recent = &mut self.status.public.recent;
            if recent.len() >= common::RECENT_PAGES {
                recent.remove(0);
            }
            recent.push(common::RecentPage {
                url: url.to_string(),
                title: title.to_owned(),
                at: unix_now(),
            });
        }
    }

    /// Pages `scope` ingested within the minute before `now`.
    pub(super) fn per_minute(&mut self, scope: Scope, now: Instant) -> u32 {
        self.ingests.get_mut(&scope).map_or(0, |times| {
            prune(times, now);
            u32::try_from(times.len()).unwrap_or(u32::MAX)
        })
    }
}

/// `status`' counts of `scope`.
pub(super) fn scope_status(status: &mut CrawlStatus, scope: Scope) -> &mut ScopeStatus {
    match scope {
        Scope::Public => &mut status.public,
        Scope::Private => &mut status.private,
    }
}

pub(super) use common::unix_now;

/// Drops the times older than the rate window.
fn prune(times: &mut VecDeque<Instant>, now: Instant) {
    while times
        .front()
        .is_some_and(|at| now.saturating_duration_since(*at) >= RATE_WINDOW)
    {
        times.pop_front();
    }
}
