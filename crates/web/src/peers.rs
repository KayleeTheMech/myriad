//! The peers page (D0069, D0069) and the words other pages use for peers.

use askama::Template;
use axum::{
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};

use common::{FiltersSummary, PeerOutcome, PeerReport, SkipReason, Trust};

use crate::{
    filter_info::{badge_class, bounded, filter_text, host_tone},
    format::{ago, compact, span, until},
    render::render,
    state::{AppState, unix_now},
    stats::{StatTile, open_tiles},
};

/// One peer a search asked, as the results page lists it.
pub(crate) struct PeerRow {
    pub(crate) url: String,
    pub(crate) trust: &'static str,
    pub(crate) outcome: &'static str,
    /// What the peer did with the search's filters ([`filters_text`]); `None` when it was sent
    /// none.
    pub(crate) filters: Option<String>,
}

impl From<PeerReport> for PeerRow {
    fn from(peer: PeerReport) -> Self {
        PeerRow {
            url: peer.url,
            trust: trust_name(peer.trust),
            outcome: outcome_name(peer.outcome),
            filters: peer.filters.as_ref().map(filters_text),
        }
    }
}

/// A peer's report on a search's filters in counts: "applied 1 of 2 filters (1 rate
/// limit)", or "2 filters sent, not reported" from a peer of an earlier build. Never a filter's
/// name.
pub(crate) fn filters_text(summary: &FiltersSummary) -> String {
    let filters = if summary.sent == 1 {
        "filter"
    } else {
        "filters"
    };
    let Some(applied) = summary.applied else {
        return format!("{} {filters} sent, not reported", summary.sent);
    };
    let mut text = format!("applied {applied} of {} {filters}", summary.sent);
    if !summary.skipped.is_empty() {
        let skipped: Vec<String> = (summary.skipped.iter())
            .map(|(reason, count)| format!("{count} {}", skip_name(*reason)))
            .collect();
        text.push_str(&format!(" ({})", skipped.join(", ")));
    }
    text
}

fn skip_name(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::RateLimit => "rate limit",
        SkipReason::Fetching => "fetching",
        SkipReason::NotInIndex => "not in its index yet",
        SkipReason::UnknownHost => "host unknown to it",
        SkipReason::FetchFailed => "fetch failed",
        SkipReason::NotHeld => "not held",
        SkipReason::Other => "other reason",
    }
}

/// A filter a peer names, as a tag in its tone.
struct PeerFilter {
    name: String,
    class: &'static str,
    /// The host's title, else the preset one, else the name.
    title: String,
}

impl From<&common::FilterInfo> for PeerFilter {
    fn from(filter: &common::FilterInfo) -> Self {
        let preset = filter_text(&filter.name);
        PeerFilter {
            class: badge_class(
                host_tone(filter.tone.as_deref()).or_else(|| preset.map(|(_, _, tone)| tone)),
            ),
            title: match &filter.title {
                Some(title) if !title.trim().is_empty() => {
                    bounded(title, common::FILTER_TITLE_CHARS)
                }
                _ => preset.map_or_else(|| filter.name.clone(), |(title, _, _)| title.to_owned()),
            },
            name: bounded(&filter.name, common::FILTER_TITLE_CHARS),
        }
    }
}

/// One peer on the peers page.
struct PeerCard {
    url: String,
    trust: &'static str,
    state: &'static str,
    weight: String,
    /// "in 5 min" while suspended.
    suspended: Option<String>,
    /// When the last query was sent, "2 min ago".
    last_contact: Option<String>,
    /// What it did with the filters of the last search that sent it some, in counts.
    filters: Option<String>,
    /// From the peer's last `/federation/info`; all `None` before the first.
    pages: Option<String>,
    publishes: Vec<PeerFilter>,
    subscribes: Vec<PeerFilter>,
    version: Option<String>,
    up: Option<String>,
    info_age: Option<String>,
    /// What an incompatible peer announced.
    incompatible: Option<String>,
}

impl PeerCard {
    fn new(peer: &common::PeerState, now: u64) -> PeerCard {
        let info = peer.info.as_ref();
        PeerCard {
            url: peer.url.clone(),
            trust: trust_name(peer.trust),
            state: peer_state_name(peer, now),
            weight: format!("{:.2}", peer.weight),
            suspended: peer
                .suspended_until
                .filter(|until| *until > now)
                .map(|at| until(now, at)),
            last_contact: peer.last_outcome_at.map(|at| ago(now, at)),
            filters: peer.last_filters.as_ref().map(filters_text),
            pages: info.and_then(|info| info.pages).map(compact),
            publishes: info.map_or_else(Vec::new, |info| {
                info.hosts.iter().map(PeerFilter::from).collect()
            }),
            subscribes: info.map_or_else(Vec::new, |info| {
                info.subscribes.iter().map(PeerFilter::from).collect()
            }),
            version: info.map(|info| info.version.clone()),
            up: info.map(|info| span(info.uptime_secs)),
            info_age: peer.info_at.map(|at| ago(now, at)),
            incompatible: announced(peer),
        }
    }

    /// The state tag's colour: green answered, red suspended, amber any failure, grey unknown.
    fn state_class(&self) -> &'static str {
        match self.state {
            "answered" => "is-success is-light",
            "suspended" => "is-danger is-light",
            "not asked yet" | "not asked" => "",
            _ => "is-warning is-light",
        }
    }
}

#[derive(Template)]
#[template(path = "peers/peers.html")]
struct PeersPage {
    /// `None`: the engine did not answer, or the visitor may not see the peers.
    peers: Option<Vec<PeerCard>>,
    /// "3 peers, 2 answering" in place of the cards for a visitor who may not see them.
    summary: Option<String>,
    stats: Vec<StatTile>,
    // The search form of `base.html`, as on the front page.
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
}

/// `GET /peers`: every configured peer with its trust, state and what it last said of itself;
/// to a visitor who may not see them, their number and how many answer.
pub(crate) async fn peers_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let (peers, mut stats, defaults) = tokio::join!(
        state.engine_get::<Vec<common::PeerState>>("peers"),
        state.stats(),
        state.switch_defaults(),
    );
    open_tiles(&mut stats, "/peers");
    let now = unix_now();
    let peers = peers
        .inspect_err(|err| tracing::warn!("engine peers unavailable: {err}"))
        .ok();
    let (peers, summary) = match peers {
        Some(peers) if !peers.is_empty() && !state.peers_visible(&headers) => {
            (None, Some(peer_summary(&peers, now)))
        }
        peers => (
            peers.map(|peers| peers.iter().map(|peer| PeerCard::new(peer, now)).collect()),
            None,
        ),
    };
    let shown_by_login = peers.is_some() && !state.peers_public;
    let mut response = render(
        StatusCode::OK,
        &PeersPage {
            peers,
            summary,
            stats,
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
        },
    );
    // Shown for a login: no shared cache may hand it to the next visitor.
    if shown_by_login {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    response
}

/// "3 peers, 2 answering": what a visitor sees of the peers without their addresses.
pub(crate) fn peer_summary(peers: &[common::PeerState], now: u64) -> String {
    let answering = peers
        .iter()
        .filter(|peer| peer_state_name(peer, now) == "answered")
        .count();
    count_line(peers.len(), answering)
}

/// "3 peers, 2 answering": the peers' number without their addresses.
fn count_line(peers: usize, answering: usize) -> String {
    let peers_word = if peers == 1 { "peer" } else { "peers" };
    format!("{peers} {peers_word}, {answering} answering")
}

/// The same line for one search's peers, for a visitor who may not see their addresses.
pub(crate) fn report_summary(peers: &[PeerRow]) -> String {
    let answering = peers
        .iter()
        .filter(|peer| peer.outcome == "answered")
        .count();
    count_line(peers.len(), answering)
}

pub(crate) fn trust_name(trust: Trust) -> &'static str {
    match trust {
        Trust::High => "high",
        Trust::Low => "low",
    }
}

fn outcome_name(outcome: PeerOutcome) -> &'static str {
    match outcome {
        PeerOutcome::Answered => "answered",
        PeerOutcome::Timeout => "timeout",
        PeerOutcome::Error => "error",
        PeerOutcome::BadSignature => "bad signature",
        PeerOutcome::KeyMismatch => "key mismatch",
        PeerOutcome::BackingOff => "backing off",
        PeerOutcome::Suspended => "suspended",
        PeerOutcome::NotAsked => "not asked",
        PeerOutcome::Incompatible => "incompatible",
    }
}

/// What the peer announced when it is incompatible: "announces protocol 2, this node speaks 1".
fn announced(peer: &common::PeerState) -> Option<String> {
    let text = peer.incompatible.as_deref()?;
    let text = text
        .chars()
        .filter(char::is_ascii_graphic)
        .collect::<String>();
    let ours = common::signing::PROTOCOL;
    Some(match text.as_str() {
        "none" | "" => format!("announces no protocol version, this node speaks {ours}"),
        _ => format!("announces protocol {text}, this node speaks {ours}"),
    })
}

/// [`peer_state_name`] with what an incompatible peer announced, for the dashboard.
pub(crate) fn peer_state_text(peer: &common::PeerState, now: u64) -> String {
    let name = peer_state_name(peer, now);
    match (name, announced(peer)) {
        ("incompatible", Some(what)) => format!("{name} ({what})"),
        _ => name.to_owned(),
    }
}

/// A configured peer's state from the engine's `GET /peers`, in the words of the results page:
/// suspended while it is, else the last query's outcome.
pub(crate) fn peer_state_name(peer: &common::PeerState, now: u64) -> &'static str {
    if peer.suspended_until.is_some_and(|until| until > now) {
        return "suspended";
    }
    peer.last_outcome.map_or("not asked yet", outcome_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dashboard_names_what_an_incompatible_peer_announced() {
        let peer: common::PeerState = serde_json::from_value(serde_json::json!({
            "url": "http://a:29174", "trust": "high", "weight": 1.0,
            "last_outcome": "incompatible", "incompatible": "2\u{7}x",
        }))
        .unwrap();
        assert_eq!(
            peer_state_text(&peer, 0),
            "incompatible (announces protocol 2x, this node speaks 1)"
        );
    }

    #[test]
    fn a_peers_filters_report_reads_as_counts() {
        let summary = |sent, applied, skipped: &[(SkipReason, usize)]| FiltersSummary {
            sent,
            applied,
            skipped: skipped.iter().copied().collect(),
        };
        assert_eq!(
            filters_text(&summary(1, Some(1), &[])),
            "applied 1 of 1 filter"
        );
        assert_eq!(
            filters_text(&summary(
                4,
                Some(1),
                &[(SkipReason::RateLimit, 1), (SkipReason::Fetching, 2)]
            )),
            "applied 1 of 4 filters (1 rate limit, 2 fetching)"
        );
        assert_eq!(
            filters_text(&summary(2, None, &[])),
            "2 filters sent, not reported"
        );
    }
}
