//! The maintainer dashboard (D0086): a page that polls the node's crawler and engine. Private-
//! crawl host names never reach the template; the private scope is passed on as counts only.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use askama::Template;
use axum::{http::StatusCode, response::Response};
use serde::Deserialize;

use common::{
    CrawlStatus, DomainCounts, DomainOrigin, DroppedLinks, FILTER_EVENTS, FilterEvent,
    FilterEventKind, FilterSet, HostCounts, NodeStats, Refusals, ScopeStatus,
};

use super::labels::{self, LabelsPanel};
use super::outside::{self, OutsidePanel};
use super::seeds::{self, SeedsPanel};
use crate::{
    csrf::Visitor,
    filter_info::{bounded, use_name},
    format::{ago, bytes_text, day_text, span, until, utc_text},
    peers::{filters_text, peer_state_text, trust_name},
    poll::poll,
    render::render,
    state::{AppState, unix_now},
    stats::{StatTile, stat_tiles},
};

/// Rows of the public host table; a long crawl would otherwise make the page unreadable on a
/// projected screen.
const PUBLIC_HOST_ROWS: usize = 50;

#[derive(Template)]
#[template(path = "maintainer/dashboard.html")]
struct DashboardPage {
    /// `None`: the crawler did not answer.
    crawl: Option<CrawlView>,
    /// `None`: the engine's `/filters` did not answer.
    releases: Option<Vec<ReleaseRow>>,
    /// Newest first, at most [`FILTER_EVENTS`], from whichever services answered.
    events: Vec<EventRow>,
    /// `None`: the engine's `/stats` did not answer.
    stats: Option<Vec<StatTile>>,
    /// Each peer's URL, trust and state; the dashboard always shows them (PQ14). `None`: the
    /// engine's `/peers` did not answer.
    peers: Option<Vec<(String, &'static str, String)>>,
    /// Filters whose holder is silent or whose held release expired, each with the filter name
    /// to adopt when this node is the root and the filter has a holder order.
    holder_notices: Vec<(String, Option<String>)>,
    adopt_token: String,
    /// The member's own certificate expiry and renewal day; `None` when the engine reports none.
    certificate_line: Option<String>,
    /// Set when the last poll-driven renewal failed.
    renewal_failed: Option<String>,
    /// Set when the engine counted revocation answers the root's signature did not cover.
    forged_revocations: Option<String>,
    /// Revoked members the root still answers: fingerprint, answers, last time (UTC text).
    revoked_polling: Vec<(String, u64, String)>,
    /// Free space per service ("index 3.1 GiB"); empty when none reported one.
    disk_free: Vec<String>,
    /// Set when a service's data directory has less free than `MYRIAD_DISK_WARN_BYTES`.
    disk_warning: Option<String>,
    logout_token: String,
    labels: LabelsPanel,
    /// `None`: the crawler's `/seeds` did not answer.
    volunteered: Option<SeedsPanel>,
    /// `None`: the engine's `/users/outside` did not answer.
    outside: Option<OutsidePanel>,
}

/// The crawler's `/status` as the dashboard shows it. The private scope keeps no host name.
struct CrawlView {
    /// `MYRIAD_ACCEPT_UNVERIFIED_TLS` is on (D0031).
    accept_unverified_tls: bool,
    public_finished: bool,
    /// At most [`PUBLIC_HOST_ROWS`], most fetched first, then most queued.
    public_hosts: Vec<HostRow>,
    /// All public hosts, shown or not; the total sums them all.
    public_host_count: usize,
    public_total: HostCounts,
    /// At most [`PUBLIC_DOMAIN_ROWS`], most fetched first.
    public_domains: Vec<DomainRow>,
    public_domain_count: usize,
    /// Percent of the fetches on a configured or volunteered seed's domain.
    seed_share: u64,
    public_dropped: DroppedLinks,
    public_refused: Refusals,
    public_pace: Pace,
    /// The public crawl's last pages, newest first; the private scope's are never read.
    recent: Vec<RecentRow>,
    /// The seed scan's line; `None` without `MYRIAD_SCAN_CIDRS`.
    scan: Option<ScanLine>,
    private_finished: bool,
    private_hosts: usize,
    private_total: HostCounts,
    private_refused: Refusals,
    private_pace: Pace,
}

struct HostRow {
    host: String,
    counts: HostCounts,
}

/// Rows of the dashboard's domain table.
const PUBLIC_DOMAIN_ROWS: usize = 15;

struct DomainRow {
    domain: String,
    origin: &'static str,
    counts: DomainCounts,
}

/// The most fetched of the public domains the crawler lists.
fn domain_rows(domains: &BTreeMap<String, DomainCounts>) -> Vec<DomainRow> {
    let mut rows: Vec<DomainRow> = domains
        .iter()
        .map(|(domain, &counts)| DomainRow {
            domain: domain.clone(),
            origin: match counts.origin {
                DomainOrigin::Seed => "seed",
                DomainOrigin::Volunteered => "volunteered",
                DomainOrigin::Outside => "outside",
            },
            counts,
        })
        .collect();
    rows.sort_by_key(|row| Reverse(row.counts.fetched));
    rows.truncate(PUBLIC_DOMAIN_ROWS);
    rows
}

/// The line under a crawl's heading (D0086) and its fetch errors.
struct Pace {
    /// `None` for a scope without seeds.
    started: Option<String>,
    /// Since the start; `None` with `started`.
    elapsed: Option<String>,
    pages_per_minute: u32,
    bytes: String,
    /// Reasons with a count above 0, as tags next to the refusals.
    errors: Vec<(&'static str, u32)>,
    revisiting: bool,
    /// "in 12 min" or "due"; `None` while not revisiting or nothing is indexed.
    next_revisit: Option<String>,
}

/// One of the public crawl's recent pages; also on the display page.
pub(crate) struct RecentRow {
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) host: String,
    /// Only `http` and `https` become a link.
    pub(crate) linkable: bool,
    pub(crate) ago: String,
}

struct ScanLine {
    probed: u64,
    open_ports: u64,
    hosts_added: u64,
    started: Option<String>,
    /// `None` while a pass runs.
    next: Option<String>,
}

struct ReleaseRow {
    filter: String,
    usage: &'static str,
    version: u64,
    /// When the engine took this release, from its release events; "unknown" once the event is
    /// gone (engine restart, or more recent events).
    taken: String,
    expires: String,
}

struct EventRow {
    ago: String,
    source: &'static str,
    kind: &'static str,
    filter: String,
    subject: String,
}

/// One filter's host from the engine's `GET /filters/holders`.
#[derive(Deserialize)]
struct Holder {
    filter: String,
    url: String,
    #[serde(default)]
    last_answer: Option<u64>,
    #[serde(default)]
    silent_since: Option<u64>,
    #[serde(default)]
    version: Option<u64>,
    #[serde(default)]
    expires_at: Option<u64>,
    #[serde(default)]
    inherited: bool,
    /// For a block filter with a root-signed order: the rank followed (0 for the first) and the
    /// order's length.
    #[serde(default)]
    rank: Option<usize>,
    #[serde(default)]
    holders: usize,
}

/// The dashboard's lines on the community status.
struct CommunityLines {
    certificate_line: Option<String>,
    renewal_failed: Option<String>,
    /// Hidden at 0 and when an older engine lacks the route.
    forged_revocations: Option<String>,
    /// Fingerprint, count and last time of each revoked key still polling.
    revoked_polling: Vec<(String, u64, String)>,
}

fn community_lines(community: Option<&common::community::CommunityStatus>) -> CommunityLines {
    let certificate_line = community.and_then(|status| {
        let expires = status.certificate_expires?;
        Some(match status.renewal_due {
            Some(due) => format!(
                "Node certificate valid until {}, renewal from {}",
                day_text(expires),
                day_text(due)
            ),
            None => format!("Node certificate valid until {}", day_text(expires)),
        })
    });
    let renewal_failed = community
        .and_then(|status| status.renewal_failed_last)
        .map(|at| format!("Last renewal failed at {}", utc_text(at)));
    let forged_revocations = community
        .filter(|status| status.unverified_revocation_answers > 0)
        .map(|status| {
            let last = status
                .unverified_revocation_last
                .map(|at| format!(", last {}", utc_text(at)))
                .unwrap_or_default();
            format!(
                "{} unverified revocation answers{last}",
                status.unverified_revocation_answers
            )
        });
    let revoked_polling = community
        .iter()
        .flat_map(|status| &status.revoked_still_polling)
        .map(|entry| (entry.fingerprint.clone(), entry.count, utc_text(entry.last)))
        .collect();
    CommunityLines {
        certificate_line,
        renewal_failed,
        forged_revocations,
        revoked_polling,
    }
}

/// Each peer's URL, trust and state line, with its last search's filters when it was sent some.
fn peer_rows(peers: &[common::PeerState], now: u64) -> Vec<(String, &'static str, String)> {
    peers
        .iter()
        .map(|peer| {
            let mut state = peer_state_text(peer, now);
            if let Some(filters) = &peer.last_filters {
                state = format!(
                    "{state}; filters of the last search: {}",
                    filters_text(filters)
                );
            }
            (peer.url.clone(), trust_name(peer.trust), state)
        })
        .collect()
}

pub(super) async fn dashboard(state: &AppState, visitor: &Visitor) -> Response {
    let status_url = state
        .crawler
        .join("status")
        .expect("a fixed relative path joins a base URL, checked by `app`");
    let (crawl, filters, stats, labels, peers, holders, mut volunteered, community, outside) = tokio::join!(
        poll::<CrawlStatus>(state, status_url, "crawler status"),
        poll::<FilterSet>(state, state.engine_url("filters"), "engine filters"),
        poll::<NodeStats>(state, state.engine_url("stats"), "engine stats"),
        labels::panel(state, visitor),
        poll::<Vec<common::PeerState>>(state, state.engine_url("peers"), "engine peers"),
        poll::<Vec<Holder>>(state, state.engine_url("filters/holders"), "engine holders"),
        seeds::panel(state, visitor),
        poll::<common::community::CommunityStatus>(
            state,
            state.engine_url("community/status"),
            "community status"
        ),
        outside::panel(state, visitor),
    );
    let is_root = community.as_ref().is_some_and(|status| status.is_root);
    let CommunityLines {
        certificate_line,
        renewal_failed,
        forged_revocations,
        revoked_polling,
    } = community_lines(community.as_ref());
    if let (Some(panel), Some(status)) = (&mut volunteered, &crawl) {
        panel.queued = Some(status.volunteered.queued);
    }
    let now = unix_now();
    let holder_notices = holders
        .unwrap_or_default()
        .iter()
        .take(32)
        .filter_map(|holder| {
            let adopt = (is_root && holder.holders > 0).then(|| holder.filter.clone());
            Some((holder.notice(now)?, adopt))
        })
        .collect();
    let peers = peers.map(|peers| peer_rows(&peers, now));
    let free = [
        (
            "index",
            stats.as_ref().and_then(|stats| stats.index_free_bytes),
        ),
        (
            "crawler",
            crawl.as_ref().and_then(|status| status.disk_free_bytes),
        ),
    ];
    let (disk_free, disk_warning) = disk_lines(&free, state.disk_warn_bytes);
    let mut events: Vec<(&'static str, FilterEvent)> = Vec::new();
    let crawl = crawl.map(|mut status| {
        events.extend(status.events.drain(..).map(|event| ("crawler", event)));
        CrawlView::new(status, now)
    });
    let releases = filters.map(|set| release_rows(set, &mut events, now));
    render(
        StatusCode::OK,
        &DashboardPage {
            crawl,
            releases,
            events: event_rows(events, now),
            stats: stats.map(stat_tiles),
            peers,
            holder_notices,
            adopt_token: state.csrf.token(visitor, super::adopt::PURPOSE),
            certificate_line,
            renewal_failed,
            forged_revocations,
            revoked_polling,
            disk_free,
            disk_warning,
            logout_token: state.csrf.token(visitor, "maintainer-logout"),
            labels,
            volunteered,
            outside,
        },
    )
}

/// The free space of each service that reported one, and a warning naming those below
/// `warn_bytes` (none when `warn_bytes` is 0).
fn disk_lines(free: &[(&str, Option<u64>)], warn_bytes: u64) -> (Vec<String>, Option<String>) {
    let lines = free
        .iter()
        .filter_map(|(name, bytes)| Some(format!("{name} {}", bytes_text((*bytes)?))))
        .collect();
    let low: Vec<String> = free
        .iter()
        .filter_map(|(name, bytes)| {
            let bytes = (*bytes)?;
            (bytes < warn_bytes).then(|| format!("{name} {}", bytes_text(bytes)))
        })
        .collect();
    let warning = (!low.is_empty()).then(|| {
        format!(
            "Disk space is running low ({}). A full disk stops indexing and logins; free space or enlarge the disk.",
            low.join(", ")
        )
    });
    (lines, warning)
}

/// The public crawl's recent pages, newest first.
pub(crate) fn recent_rows(scope: &ScopeStatus, now: u64) -> Vec<RecentRow> {
    scope
        .recent
        .iter()
        .rev()
        .map(|page| {
            let parsed = reqwest::Url::parse(&page.url).ok();
            let host = parsed
                .as_ref()
                .and_then(|url| url.host_str().map(str::to_owned))
                .unwrap_or_default();
            let linkable = parsed
                .as_ref()
                .is_some_and(|url| matches!(url.scheme(), "http" | "https"));
            RecentRow {
                title: if page.title.trim().is_empty() {
                    page.url.clone()
                } else {
                    page.title.clone()
                },
                url: page.url.clone(),
                host,
                linkable,
                ago: ago(now, page.at),
            }
        })
        .collect()
}

pub(crate) fn total(scope: &ScopeStatus) -> HostCounts {
    scope
        .hosts
        .values()
        .fold(HostCounts::default(), |sum, host| HostCounts {
            // The counts come from another service; an overflow must not panic the page.
            fetched: sum.fetched.saturating_add(host.fetched),
            ingested: sum.ingested.saturating_add(host.ingested),
            blocked: sum.blocked.saturating_add(host.blocked),
            queued: sum.queued.saturating_add(host.queued),
        })
}

/// The engine's releases as rows; its events join `events`, which the page merges by time.
fn release_rows(
    set: FilterSet,
    events: &mut Vec<(&'static str, FilterEvent)>,
    now: u64,
) -> Vec<ReleaseRow> {
    let rows = set
        .releases
        .iter()
        .map(|release| {
            let manifest = &release.manifest;
            let taken = set.events.iter().rev().find(|event| {
                event.kind == FilterEventKind::Release
                    && event.filter == manifest.filter
                    && event.subject == manifest.version.to_string()
            });
            ReleaseRow {
                filter: manifest.filter.clone(),
                usage: use_name(manifest.tier, release.default_role),
                version: manifest.version,
                taken: taken.map_or_else(|| "unknown".to_owned(), |event| ago(now, event.at)),
                expires: if manifest.expires_at > now {
                    format!("in {}", span(manifest.expires_at - now))
                } else {
                    "expired".to_owned()
                },
            }
        })
        .collect();
    events.extend(set.events.into_iter().map(|event| ("engine", event)));
    rows
}

/// The newest [`FILTER_EVENTS`] of the services' events, newest first.
fn event_rows(mut events: Vec<(&'static str, FilterEvent)>, now: u64) -> Vec<EventRow> {
    // Each source lists oldest first; reversed, the stable sort keeps the newest first within
    // one second.
    events.reverse();
    events.sort_by_key(|(_, event)| Reverse(event.at));
    events.truncate(FILTER_EVENTS);
    events
        .into_iter()
        .map(|(source, event)| EventRow {
            ago: ago(now, event.at),
            source,
            kind: match event.kind {
                FilterEventKind::PageBlocked => "page blocked",
                FilterEventKind::DomainCulled => "domain culled",
                FilterEventKind::Release => "release",
            },
            filter: event.filter,
            subject: event.subject,
        })
        .collect()
}

/// Tag classes for an event kind: a block red, a cull dark like "locally blocked", a release
/// green; the same fixed set the result badges use (D0085).
fn event_class(kind: &str) -> &'static str {
    match kind {
        "page blocked" => "is-danger is-light",
        "domain culled" => "is-dark",
        "release" => "is-success is-light",
        _ => "",
    }
}

impl HostRow {
    /// Pages the crawler knows of this host: fetched plus still queued. The progress bar's end.
    fn known(&self) -> u32 {
        self.counts.fetched.saturating_add(self.counts.queued)
    }

    /// `known`, but never 0: a `<progress max="0">` renders as indeterminate.
    fn bar_max(&self) -> u32 {
        self.known().max(1)
    }

    /// Nothing queued for this host any more: the crawl is through with it (or has not started).
    fn done(&self) -> bool {
        self.counts.queued == 0
    }
}

impl Pace {
    fn new(scope: &ScopeStatus, now: u64) -> Pace {
        let errors = &scope.fetch_errors;
        Pace {
            started: scope.started_at.map(utc_text),
            elapsed: scope.started_at.map(|at| span(now.saturating_sub(at))),
            pages_per_minute: scope.pages_per_minute,
            bytes: bytes_text(scope.bytes_fetched),
            errors: [
                ("timeout", errors.timeout),
                ("connect", errors.connect),
                ("TLS", errors.tls),
                ("status", errors.status),
                ("too large", errors.too_large),
                ("robots", errors.robots),
                ("other", errors.other),
            ]
            .into_iter()
            .filter(|(_, count)| *count > 0)
            .collect(),
            revisiting: scope.revisiting,
            next_revisit: scope
                .next_revisit_at
                .filter(|_| scope.revisiting)
                .map(|at| until(now, at)),
        }
    }
}

impl CrawlView {
    fn new(status: CrawlStatus, now: u64) -> Self {
        let mut public_hosts: Vec<HostRow> = status
            .public
            .hosts
            .iter()
            .map(|(host, counts)| HostRow {
                host: host.clone(),
                counts: *counts,
            })
            .collect();
        // A stable sort after the host names, so equal counts keep their order between reloads.
        public_hosts.sort_by_key(|row| Reverse((row.counts.fetched, row.counts.queued)));
        public_hosts.truncate(PUBLIC_HOST_ROWS);
        let public_total = total(&status.public);
        let seed_share = (status.public.seed_fetched * 100)
            .checked_div(u64::from(public_total.fetched))
            .unwrap_or(0);
        CrawlView {
            public_domains: domain_rows(&status.public.domains),
            public_domain_count: status.public.domain_count as usize,
            seed_share,
            public_dropped: status.public.dropped,
            accept_unverified_tls: status.accept_unverified_tls,
            public_finished: status.public.finished,
            public_total,
            public_host_count: status.public.hosts.len(),
            public_refused: status.public.refused,
            public_pace: Pace::new(&status.public, now),
            recent: recent_rows(&status.public, now),
            scan: status.scan.map(|scan| ScanLine {
                probed: scan.probed,
                open_ports: scan.open_ports,
                hosts_added: scan.hosts_added,
                started: scan.started_at.map(|at| ago(now, at)),
                next: scan.next_at.map(|at| until(now, at)),
            }),
            public_hosts,
            private_finished: status.private.finished,
            private_hosts: status.private.hosts.len(),
            private_total: total(&status.private),
            private_refused: status.private.refused,
            private_pace: Pace::new(&status.private, now),
        }
    }
}

impl Holder {
    /// The dashboard's warning: the holder is silent, the release held expired, or the node
    /// follows a later holder of the root's order; `None` when all is well.
    fn notice(&self, now: u64) -> Option<String> {
        let expired = self.expires_at.is_some_and(|at| at <= now);
        let later = self.rank.filter(|rank| *rank > 0);
        if let (Some(rank), None, false) = (later, self.silent_since, expired) {
            return Some(format!(
                "Filter {}: this node follows holder {} of {} in the root's order; the earlier ones \
                 have been silent.",
                bounded(&self.filter, 64),
                rank + 1,
                self.holders
            ));
        }
        if self.silent_since.is_none() && !expired {
            return None;
        }
        let filter = bounded(&self.filter, 64);
        let url = bounded(&self.url, 200);
        let mut text = match self.silent_since {
            Some(since) => {
                let last = match self.last_answer {
                    Some(at) => format!("its last answer was {}", ago(now, at)),
                    None => "it has not answered since this engine started".to_owned(),
                };
                format!(
                    "Filter {filter}: its holder {url} has not answered since {} ({}); {last}.",
                    utc_text(since),
                    ago(now, since)
                )
            }
            None => {
                format!("Filter {filter}: its holder {url} answers but publishes no newer release.")
            }
        };
        let held = match (self.version, self.expires_at) {
            (Some(version), Some(at)) => {
                let whose = if self.inherited {
                    "the former holder's release"
                } else {
                    "the release"
                };
                let expiry = if expired {
                    format!("expired {}", ago(now, at))
                } else {
                    format!("expires in {}", span(at - now))
                };
                format!(
                    " This node keeps {whose} v{version} in use ({expiry}) until a newer one arrives."
                )
            }
            _ => " This node holds no release of it.".to_owned(),
        };
        text.push_str(&held);
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_silent_holder_or_an_expired_release_is_said_with_since_when_and_what_stays_in_use() {
        let holder = |last, silent, expires, inherited| Holder {
            filter: "slop".to_owned(),
            url: "http://filters-2:29175/filters/slop".to_owned(),
            last_answer: last,
            silent_since: silent,
            version: Some(7),
            expires_at: expires,
            inherited,
            rank: None,
            holders: 0,
        };
        let now = 1_761_609_540;
        let second = Holder {
            rank: Some(1),
            holders: 2,
            ..holder(Some(now), None, Some(now + 60), false)
        };
        assert_eq!(
            second.notice(now).unwrap(),
            "Filter slop: this node follows holder 2 of 2 in the root's order; the earlier ones \
             have been silent."
        );
        assert_eq!(
            holder(Some(now), None, Some(now + 60), false).notice(now),
            None
        );
        assert_eq!(
            holder(
                Some(now - 7_300),
                Some(now - 7_200),
                Some(now - 3_600),
                true
            )
            .notice(now)
            .unwrap(),
            "Filter slop: its holder http://filters-2:29175/filters/slop has not answered since \
             2025-10-27 21:59 UTC (2 h ago); its last answer was 2 h ago. This node keeps the \
             former holder's release v7 in use (expired 1 h ago) until a newer one arrives."
        );
        assert_eq!(
            holder(None, Some(now - 120), Some(now + 600), false)
                .notice(now)
                .unwrap(),
            "Filter slop: its holder http://filters-2:29175/filters/slop has not answered since \
             2025-10-27 23:57 UTC (2 min ago); it has not answered since this engine started. \
             This node keeps the release v7 in use (expires in 10 min) until a newer one arrives."
        );
        assert_eq!(
            holder(Some(now), None, Some(now - 60), false)
                .notice(now)
                .unwrap(),
            "Filter slop: its holder http://filters-2:29175/filters/slop answers but publishes no \
             newer release. This node keeps the release v7 in use (expired 1 min ago) until a newer \
             one arrives."
        );
    }
}
