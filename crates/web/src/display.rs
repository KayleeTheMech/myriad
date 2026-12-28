//! The public display page (D0088, D0097): the monitor's page and the one a flyer
//! points to. Login-free and read-only: the stats strip, the public crawl's progress, its last
//! pages and the peers (their addresses for a login, or for everyone where configured).
//! Nothing of the private crawl, no refusal reasons, no events.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use askama::Template;
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

use common::{CrawlStatus, NodeStats, PeerState, qr};

use crate::{
    filter_info::bounded,
    format::compact,
    maintainer::dashboard::{recent_rows, total},
    peers::{peer_state_name, peer_summary, trust_name},
    poll::poll,
    render::render,
    state::{AppState, unix_now},
    stats::stat_tiles,
};

/// How long one aggregated answer serves every visitor: many browsers polling every 5 s cost
/// the crawler and engine one poll per this.
const CACHE: Duration = Duration::from_secs(2);

/// The last answer and when it was made; the lock is held while polling, so visitors arriving
/// meanwhile wait for that poll instead of starting their own.
pub(crate) type Cache = tokio::sync::Mutex<Option<(Instant, Arc<DisplayData>)>>;

/// What the page shows, also `GET /display/data` for `static/js/display.js`. Figures come as the
/// text shown, so the script only places them. A block whose service did not answer is `None`.
#[derive(Serialize, Clone)]
pub(crate) struct DisplayData {
    stats: Option<Vec<Tile>>,
    crawl: Option<Crawl>,
    /// Newest first; empty without the crawler.
    recent: Vec<Recent>,
    /// Left out for a visitor who may not see peer addresses (`AppState::peers_visible`).
    peers: Option<Vec<Peer>>,
    /// "3 peers, 2 answering", for everyone; `None` without the engine.
    peer_summary: Option<String>,
    /// The engine answered and has no peers: a lone node shows no peers box at all. Peers are
    /// configuration, so the script never needs to add the box later.
    #[serde(skip)]
    lone: bool,
}

#[derive(Serialize, Clone)]
struct Tile {
    value: String,
    label: &'static str,
    /// A symbol id of `static/lucide/lucide.svg`.
    icon: &'static str,
}

/// The public crawl only.
#[derive(Serialize, Clone)]
struct Crawl {
    /// "running", "revisiting" or "finished".
    state: &'static str,
    hosts: String,
    /// "host" or "hosts".
    hosts_label: &'static str,
    fetched: String,
    /// Pages the index accepted from this crawl; the stats strip's "pages indexed" is the
    /// index's own count, after purges and across crawler restarts.
    ingested: String,
    queued: String,
}

#[derive(Serialize, Clone)]
struct Recent {
    /// Absent unless `MYRIAD_DISPLAY_TITLES = titles`.
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    host: String,
}

/// Rows of "Just indexed": few and large, readable from across a room.
const RECENT_SHOWN: usize = 8;

/// Characters of a host on the display; a crawled name can be as long as DNS allows.
const HOST_CHARS: usize = 64;

/// `host` cut to `HOST_CHARS` characters, with an ellipsis as the last one when cut.
fn bounded_host(host: String) -> String {
    if host.chars().count() <= HOST_CHARS {
        return host;
    }
    let mut cut: String = host.chars().take(HOST_CHARS - 1).collect();
    cut.push('…');
    cut
}

#[derive(Serialize, Clone)]
struct Peer {
    url: String,
    trust: &'static str,
    state: &'static str,
}

#[derive(Template)]
#[template(path = "display/display.html")]
struct DisplayPage<'a> {
    data: &'a DisplayData,
    try_it: Option<&'a TryIt>,
}

/// The "Try it" panel (D0097): the address visitors open the node by, its QR code and how to get
/// an invite.
pub(crate) struct TryIt {
    url: String,
    /// Inline SVG made by `qr`; `None` for an address too long for version 6.
    qr: Option<String>,
    invite: String,
}

impl TryIt {
    pub(crate) fn new(url: String, invite: &str) -> TryIt {
        let qr =
            qr::encode(url.as_bytes()).map(|code| qr::svg(&code, &format!("QR code of {url}")));
        TryIt {
            qr,
            invite: bounded(invite, 200),
            url,
        }
    }
}

/// `GET /display`.
pub async fn page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let data = data_for(&state, &headers).await;
    let mut response = render(
        StatusCode::OK,
        &DisplayPage {
            data: &data,
            try_it: state.try_it.as_deref(),
        },
    );
    // Peers shown for a login: no shared cache may hand them to the next visitor.
    if data.peers.is_some() && !state.peers_public {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    response
}

/// `GET /display/data`.
pub async fn json(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let mut response = Json(&*data_for(&state, &headers).await).into_response();
    // Each poll wants the current figures; the 2 s cache is the server's.
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The shared answer, without the peers' addresses for a visitor who may not see them.
async fn data_for(state: &AppState, headers: &HeaderMap) -> Arc<DisplayData> {
    let data = data(state).await;
    if data.peers.is_none() || state.peers_visible(headers) {
        return data;
    }
    let mut counts_only = (*data).clone();
    counts_only.peers = None;
    Arc::new(counts_only)
}

async fn data(state: &AppState) -> Arc<DisplayData> {
    let mut cache = state.display.lock().await;
    if let Some((at, data)) = cache.as_ref()
        && at.elapsed() < CACHE
    {
        return data.clone();
    }
    let data = Arc::new(collect(state).await);
    *cache = Some((Instant::now(), data.clone()));
    data
}

async fn collect(state: &AppState) -> DisplayData {
    let status_url = state
        .crawler
        .join("status")
        .expect("a fixed relative path joins a base URL, checked by `app`");
    let (crawl, stats, peers) = tokio::join!(
        poll::<CrawlStatus>(state, status_url, "crawler status"),
        poll::<NodeStats>(state, state.engine_url("stats"), "engine stats"),
        poll::<Vec<PeerState>>(state, state.engine_url("peers"), "engine peers"),
    );
    let now = unix_now();
    let recent = crawl.as_ref().map_or_else(Vec::new, |status| {
        let rows = recent_rows(&status.public, now);
        if state.display_titles {
            return rows
                .into_iter()
                .take(RECENT_SHOWN)
                .map(|row| Recent {
                    title: Some(row.title),
                    host: bounded_host(row.host),
                })
                .collect();
        }
        // Hosts only, each once: a title is text from a network nobody vets.
        let mut hosts: Vec<Recent> = Vec::new();
        for row in rows {
            if hosts.len() < RECENT_SHOWN
                && !row.host.is_empty()
                && hosts.iter().all(|seen| seen.host != row.host)
            {
                hosts.push(Recent {
                    title: None,
                    host: bounded_host(row.host),
                });
            }
        }
        hosts
    });
    DisplayData {
        stats: stats.map(|stats| {
            stat_tiles(stats)
                .into_iter()
                .map(|tile| Tile {
                    value: tile.value,
                    label: tile.label,
                    icon: tile.icon,
                })
                .collect()
        }),
        crawl: crawl.map(|mut status| {
            // Only the public scope is read; the private one never leaves this function.
            let public = &mut status.public;
            // A host done with nothing indexed (a refused or failed fetch, such as the testbed's
            // intranet.test reached by a public link) is no host the kiosk crawled.
            public
                .hosts
                .retain(|_, counts| counts.ingested > 0 || counts.queued > 0);
            let total = total(public);
            let state = if public.revisiting {
                "revisiting"
            } else if public.finished {
                "finished"
            } else {
                "running"
            };
            Crawl {
                state,
                hosts: compact(public.hosts.len() as u64),
                hosts_label: if public.hosts.len() == 1 {
                    "host"
                } else {
                    "hosts"
                },
                fetched: compact(total.fetched.into()),
                ingested: compact(total.ingested.into()),
                queued: compact(total.queued.into()),
            }
        }),
        recent,
        lone: peers.as_ref().is_some_and(Vec::is_empty),
        peer_summary: peers.as_ref().map(|peers| peer_summary(peers, now)),
        peers: peers.map(|peers| {
            peers
                .iter()
                .map(|peer| Peer {
                    url: peer.url.clone(),
                    trust: trust_name(peer.trust),
                    state: peer_state_name(peer, now),
                })
                .collect()
        }),
    }
}
