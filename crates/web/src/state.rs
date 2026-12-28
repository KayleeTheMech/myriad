//! The shared state of every handler: the service URLs, the engine client and the limits.

use std::{
    net::{IpAddr, Ipv4Addr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::http::{HeaderMap, StatusCode};
use serde::de::DeserializeOwned;

use common::{NodeStats, SearchDefaults, limits::address_key};

use crate::{
    client::{client, forward_client},
    config::Config,
    csrf, display,
    filter_info::{FilterInfo, filters_path},
    footer::Footer,
    images::Images,
    maintainer::auth::Maintainer,
    session,
    stats::{StatTile, stat_tiles},
    submit::Submissions,
};

/// Above the engine's own bounds (index 10 s, peers at most `MYRIAD_FEDERATION_TIMEOUT_MS`), so
/// only a hung engine is cut off.
pub(crate) const ENGINE_TIMEOUT: Duration = Duration::from_secs(12);
/// `GET /defaults` reads only the engine's config; kept short because every page waits for it.
pub(crate) const DEFAULTS_TIMEOUT: Duration = Duration::from_secs(2);
/// Largest form body, read within 10 s. The largest form is a tag form: its `back` field holds a
/// results path with a query of up to 8,192 bytes, about 41,000 bytes once percent-encoded twice,
/// next to a result URL (peers send at most 2,048 bytes).
pub const MAX_FORM_BYTES: usize = 64 * 1024;

/// Filter previews on `/subscribe` per client address: each makes the engine fetch a host's
/// index (security review 2, L1). 20 a minute after a burst of 5.
const PREVIEWS: governor::Quota =
    governor::Quota::per_minute(std::num::NonZeroU32::new(20).unwrap())
        .allow_burst(std::num::NonZeroU32::new(5).unwrap());

/// `per_minute` actions a minute per address after a burst of a third of it. The searches are
/// generous (a stand's kiosk shares one address among many visitors); the writes default to 30,
/// well above a visitor tagging by hand, yet a script minting visitor cookies cannot fill the
/// engine's queues.
fn search_quota(per_minute: u32) -> governor::Quota {
    let per_minute = std::num::NonZeroU32::new(per_minute.max(1)).expect("at least 1");
    let burst = std::num::NonZeroU32::new((per_minute.get() / 3).max(1)).expect("at least 1");
    governor::Quota::per_minute(per_minute).allow_burst(burst)
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) engine: reqwest::Url,
    /// The node's crawler, polled by the maintainer dashboard and the display page.
    pub(crate) crawler: reqwest::Url,
    pub(crate) http: reqwest::Client,
    pub(crate) csrf: Arc<csrf::Csrf>,
    /// `None`: no maintainer secret configured, so the dashboard is off.
    pub(crate) maintainer: Option<Arc<Maintainer>>,
    /// The filters service's maintainer port, for the dashboard's labels.
    pub(crate) filters_maintainer: Option<reqwest::Url>,
    /// The dashboard warns below this many free bytes in a service's data directory.
    pub(crate) disk_warn_bytes: u64,
    /// Tag, allowlist and submit actions by client address: each one makes the engine write
    /// its local state, so made-up visitor cookies must not make that free (security review C2).
    pub(crate) writes: Arc<Limiter>,
    /// `/subscribe` previews by client address.
    pub(crate) previews: Arc<Limiter>,
    /// `GET /search` by client address: each one costs an index search and, unless local only,
    /// a query to every peer.
    pub(crate) searches: Arc<Limiter>,
    /// Users' web sessions (D0078).
    pub(crate) sessions: Arc<session::Sessions>,
    /// The display page's last aggregated answer.
    pub(crate) display: Arc<display::Cache>,
    /// The display page's "Try it" panel, made once at startup; `None` without an address.
    pub(crate) try_it: Option<Arc<display::TryIt>>,
    /// `MYRIAD_PEERS_SHOWN_TO = everyone`.
    pub(crate) peers_public: bool,
    /// `MYRIAD_DISPLAY_TITLES = titles`: the display shows crawled page titles.
    pub(crate) display_titles: bool,
    /// `MYRIAD_TAG_PROBATION_DAYS`: days a new certificate's votes count only as reports.
    pub(crate) tag_probation_days: Option<u32>,
    /// The footer's operator links.
    pub(crate) footer: Arc<Footer>,
    /// The operator's images, read once at startup.
    pub(crate) images: Arc<Images>,
    /// "Index your webpage": the challenge signer and what correct answers recorded.
    pub(crate) submissions: Arc<Submissions>,
}

/// What the engine's answer to a POST says; the body is its plain-text message or JSON.
pub(crate) struct Reply {
    pub(crate) status: StatusCode,
    pub(crate) body: String,
}

impl AppState {
    /// `maintainer_secret`: the content of `config.maintainer_token_file`; `None` leaves the
    /// dashboard off.
    pub(crate) fn new(
        config: &Config,
        maintainer_secret: Option<&str>,
    ) -> Result<AppState, Box<dyn std::error::Error>> {
        let secure_cookie = config.secure_cookie;
        let data_dir = config.data_dir.as_deref().map(std::path::Path::new);
        let sessions = session::Sessions::load(
            data_dir,
            secure_cookie,
            config.session_days * 86_400,
            config.sessions_per_user,
        )?;
        // A malformed public address stops the web at startup, naming the variable.
        if let Some(url) = config.visitor_url() {
            base_url("MYRIAD_PUBLIC_URL", &url)?;
        }
        let maintainer = match maintainer_secret {
            Some(secret) => {
                let mut maintainer = Maintainer::new(secret, secure_cookie)?;
                maintainer.token_file = config.maintainer_token_file.clone();
                Some(Arc::new(maintainer))
            }
            None => None,
        };
        Ok(AppState {
            engine: base_url("MYRIAD_ENGINE_URL", &config.engine_url)?,
            crawler: base_url("MYRIAD_CRAWLER_URL", &config.crawler_url)?,
            http: reqwest::Client::builder().timeout(ENGINE_TIMEOUT).build()?,
            csrf: Arc::new(csrf::Csrf::new(secure_cookie)?),
            maintainer,
            filters_maintainer: config
                .filters_maintainer_url
                .as_deref()
                .map(|url| base_url("MYRIAD_FILTERS_MAINTAINER_URL", url))
                .transpose()?,
            writes: Arc::new(Limiter::new(search_quota(config.write_per_minute))),
            previews: Arc::new(Limiter::new(PREVIEWS)),
            searches: Arc::new(Limiter::new(search_quota(config.search_per_minute))),
            sessions: Arc::new(sessions),
            display: Arc::default(),
            try_it: config
                .visitor_url()
                .map(|url| Arc::new(display::TryIt::new(url, &config.display_invite))),
            peers_public: config.peers_public,
            disk_warn_bytes: config.disk_warn_bytes,
            display_titles: config.display_titles,
            tag_probation_days: config.tag_probation_days,
            footer: Arc::new(Footer::new(config)),
            images: Arc::new(match &config.images_dir {
                Some(dir) => Images::load(std::path::Path::new(dir))?,
                None => Images::default(),
            }),
            submissions: Arc::new(Submissions::new(config)?),
        })
    }

    /// Whether this request may see peer addresses and trust (PQ14): with
    /// `MYRIAD_PEERS_SHOWN_TO = everyone`, else for a logged-in user or the maintainer.
    pub(crate) fn peers_visible(&self, headers: &HeaderMap) -> bool {
        self.peers_public
            || session::current_user().is_some()
            || self
                .maintainer
                .as_ref()
                .is_some_and(|maintainer| maintainer.logged_in(headers))
    }

    pub(crate) fn engine_url(&self, path: &str) -> reqwest::Url {
        self.engine
            .join(path)
            .expect("fixed relative paths join a base URL, checked by `new`")
    }

    pub(crate) async fn engine_get<T: DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<T, reqwest::Error> {
        let result: Result<T, reqwest::Error> = async {
            forward_client(self.http.get(self.engine_url(path)))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await
        }
        .await;
        result.map_err(reqwest::Error::without_url)
    }

    /// GET whose answer comes back as a `Reply` whatever its status; only transport errors fail.
    pub(crate) async fn engine_get_reply(&self, path: &str) -> Result<Reply, reqwest::Error> {
        let result: Result<Reply, reqwest::Error> = async {
            let response = forward_client(self.http.get(self.engine_url(path)))
                .send()
                .await?;
            let status = response.status();
            Ok(Reply {
                status,
                body: response.text().await?,
            })
        }
        .await;
        result.map_err(reqwest::Error::without_url)
    }

    /// Sends `body` as JSON; any HTTP status comes back as a `Reply`, only transport errors fail.
    pub(crate) async fn engine_post(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<Reply, reqwest::Error> {
        let result: Result<Reply, reqwest::Error> = async {
            let response = forward_client(self.http.post(self.engine_url(path)))
                .json(body)
                .send()
                .await?;
            let status = response.status();
            Ok(Reply {
                status,
                body: response.text().await?,
            })
        }
        .await;
        result.map_err(reqwest::Error::without_url)
    }

    /// The engine's filters as this request may use them: the node's, and with a session the
    /// user's own subscriptions after them (D0078).
    pub(crate) async fn filters(&self) -> Result<Vec<FilterInfo>, reqwest::Error> {
        self.engine_get(&filters_path()).await
    }

    /// The engine's switch defaults (D0012), asked for on every page so a changed engine
    /// config shows at once. `None` when the engine does not answer.
    pub(crate) async fn switch_defaults(&self) -> Option<SearchDefaults> {
        let result: Result<SearchDefaults, reqwest::Error> = async {
            forward_client(self.http.get(self.engine_url("defaults")))
                .timeout(DEFAULTS_TIMEOUT)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await
        }
        .await;
        result
            .inspect_err(|err| tracing::warn!("engine defaults unavailable: {err}"))
            .ok()
    }

    /// The stats strip; empty when the engine has no `/stats`, so the page shows without it.
    pub(crate) async fn stats(&self) -> Vec<StatTile> {
        match self.engine_get::<NodeStats>("stats").await {
            Ok(stats) => stat_tiles(stats),
            Err(err) => {
                tracing::debug!("engine stats unavailable: {err}");
                Vec::new()
            }
        }
    }
}

/// A service URL the handlers join fixed paths onto. One that cannot be a base, such as
/// `engine-1:29173` (scheme `engine-1`), fails startup rather than every request.
fn base_url(name: &str, url: &str) -> Result<reqwest::Url, String> {
    let parsed = reqwest::Url::parse(url).map_err(|err| format!("{name}: {err}"))?;
    if parsed.cannot_be_a_base() {
        return Err(format!("{name}: expected http://host:port, got {url:?}"));
    }
    Ok(parsed)
}

/// Counts one request of the request's client (the D0065 address) against `limiter`;
/// false once it is over.
pub(crate) fn admitted(limiter: &Limiter) -> bool {
    // Without a peer address (a router served bare in tests) every request shares one budget.
    limiter.admit(client().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)))
}

/// Keys a map of this size may hold before the first sweep.
const SWEEP_FLOOR: usize = 1024;

/// A rate limit per client address (`address_key`). Keys whose budget has refilled are dropped,
/// without a background task, whenever the map has doubled since the last sweep: a sweep walks
/// the map once per as many new keys as it held, so many addresses (an IPv6 /48 has 65,536
/// /64 keys) cost no walk per request, and the map stays within twice the keys still refilling.
pub(crate) struct Limiter {
    keys: governor::DefaultKeyedRateLimiter<IpAddr>,
    sweep_at: AtomicUsize,
}

impl Limiter {
    pub(crate) fn new(quota: governor::Quota) -> Self {
        Self {
            keys: governor::RateLimiter::keyed(quota),
            sweep_at: AtomicUsize::new(SWEEP_FLOOR),
        }
    }

    /// Counts one request of `client`; false once it is over.
    pub(crate) fn admit(&self, client: IpAddr) -> bool {
        // Concurrent requests may both sweep; the second finds little to walk.
        if self.keys.len() >= self.sweep_at.load(Ordering::Relaxed) {
            self.keys.retain_recent();
            let next = (2 * self.keys.len()).max(SWEEP_FLOOR);
            self.sweep_at.store(next, Ordering::Relaxed);
        }
        self.keys.check_key(&address_key(client)).is_ok()
    }
}

pub(crate) use common::unix_now;

#[cfg(test)]
mod tests {
    use super::*;

    /// Many addresses cost no walk of the map per request: refilled keys stay until the map has
    /// doubled since the last sweep, which then drops them, so the map stays within twice the
    /// keys still refilling.
    #[test]
    fn refilled_keys_are_swept_once_the_map_has_doubled() {
        // One request per key, refilled 250 ms later; governor keeps a key one period more.
        let limiter =
            Limiter::new(governor::Quota::with_period(Duration::from_millis(250)).unwrap());
        let key = |n: u32| IpAddr::V4(Ipv4Addr::from(n));
        for n in 0..SWEEP_FLOOR as u32 {
            assert!(limiter.admit(key(n)));
        }
        // At the floor: the sweep finds every key refilling and keeps them all.
        assert!(limiter.admit(key(10_000)));
        assert!(!limiter.admit(key(10_000)));
        assert_eq!(limiter.keys.len(), SWEEP_FLOOR + 1);
        std::thread::sleep(Duration::from_millis(750));
        // Every key has refilled, but the map has not doubled: no sweep.
        assert!(limiter.admit(key(20_000)));
        assert_eq!(limiter.keys.len(), SWEEP_FLOOR + 2);
        let mut n = 30_000;
        while limiter.keys.len() < 2 * SWEEP_FLOOR {
            assert!(limiter.admit(key(n)));
            n += 1;
        }
        // Doubled: the sweep drops the 1,025 refilled keys and keeps the 1,023 refilling ones.
        assert!(limiter.admit(key(n)));
        assert_eq!(limiter.keys.len(), SWEEP_FLOOR);
        assert!(!limiter.admit(key(20_000)));
    }
}
