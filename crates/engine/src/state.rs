//! The state both listeners share, and the background sweep of its limiters and cache.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, RateLimiter};

use common::subscription::Subscription;
use common::{FilterEvent, FilterIndex, signing};

use crate::config::Config;
use crate::{
    community, federation, filters, local, peer_filters, peers, search, shares, user_filters, users,
};

/// State shared by the user API and the federation listener.
pub struct Engine {
    pub config: Config,
    /// The index's public search; the engine has no route to the private index (D0002).
    pub index_search_url: reqwest::Url,
    pub verify_url: reqwest::Url,
    pub http: reqwest::Client,
    pub key: SigningKey,
    pub public_key: String,
    pub peers_file: PathBuf,
    /// Mirror of `peers.json`: saved keys and suspensions by peer URL.
    pub saved: Mutex<BTreeMap<String, peers::SavedPeer>>,
    /// Weight, fails in a row and backoff, by index into `config.peers`; memory only.
    pub runtime: Mutex<Vec<peers::PeerRuntime>>,
    /// Peer answers by query and peer index; memory only (D0006).
    pub cache: Mutex<peers::Cache>,
    /// Start times of re-fetch checks within the last minute.
    pub refetches: Mutex<VecDeque<Instant>>,
    pub nonces: Mutex<federation::Nonces>,
    pub per_key: DefaultKeyedRateLimiter<[u8; 32]>,
    pub per_ip: DefaultKeyedRateLimiter<IpAddr>,
    pub unknown_keys: DefaultDirectRateLimiter,
    /// The `/users/*` routes that take a login or an invite, by client address and user name.
    pub account_per_address: DefaultKeyedRateLimiter<IpAddr>,
    pub account_per_name: DefaultKeyedRateLimiter<(String, IpAddr)>,
    /// Previews and subscriptions that fetch a host outside the trusted network, by user name
    /// and node-wide (D0060).
    pub outside_per_user: DefaultKeyedRateLimiter<String>,
    pub outside_fetches: DefaultDirectRateLimiter,
    /// The client for hosts outside the trusted network (`user_filters::outside_client`).
    pub outside_http: reqwest::Client,
    /// Derived from `login.secret` (D0076): the HMAC key under which `users.json` holds login
    /// secrets, and the one for storage peppers; apart, so no chosen login's MAC is a pepper.
    pub login_key: [u8; 32],
    pub pepper_key: [u8; 32],
    /// The subscribed filters, configured ones first, then those followed from their hosts'
    /// indexes (D0058), each with its newest verified release.
    pub filters: RwLock<Vec<filters::Subscribed>>,
    /// Filters users subscribe to themselves that the node does not, each once (D0078); never in
    /// `/filters`.
    pub user_filters: RwLock<Vec<filters::Subscribed>>,
    /// Filters peers' searches named that the node does not hold itself (D0062); memory only,
    /// in `/filters` as label filters.
    pub peer_filters: Mutex<peer_filters::PeerFilters>,
    /// One new fetch of such a filter per `MYRIAD_PEER_FILTER_FETCH_SECS`, node-wide.
    pub peer_filter_fetches: DefaultDirectRateLimiter,
    /// Mirror of `local.json`.
    pub local: Mutex<local::Local>,
    /// `local.json` writes (`local::run`): set on every change, with a wake-up for the one
    /// writer task; the lock is held while a write runs and counts the writes made.
    pub local_dirty: AtomicBool,
    pub local_wake: tokio::sync::Notify,
    pub local_written: Mutex<u64>,
    /// Tags taken from their queues and not yet answered, by caller, filter and page id: true
    /// once the caller tagged the same page and filter again, so a failed send is not put back.
    pub in_flight: Mutex<HashMap<(String, String, String), bool>>,
    /// Releases taken, oldest first, at most `common::FILTER_EVENTS`; memory only (D0017).
    pub events: Mutex<VecDeque<FilterEvent>>,
    /// For the uptime in `/federation/info`.
    pub started: Instant,
    /// The root's revocation list as this member last took it, and the union of all taken.
    pub revocations: Mutex<community::Held>,
    /// Verified filter indexes of the subscribed hosts, by host key; memory only.
    pub indexes: Mutex<HashMap<String, FilterIndex>>,
    /// The index of this node's own filters service (`MYRIAD_HOSTED_FILTERS_URL`).
    pub hosted: Mutex<Option<FilterIndex>>,
    /// The crawler's and the high-trust peers' crawl offers (D0033); memory only.
    pub shares: Mutex<shares::Held>,
    /// Recent searches' merged rankings, which later pages are served from (D0047); memory
    /// only, for `search::pages::TTL`.
    pub pages: Mutex<search::Pages>,
}

impl Engine {
    /// Loads or creates the node key and the login secret and loads `peers.json`, `local.json`
    /// and the kept releases, all in `MYRIAD_DATA_DIR`. Tagger keys live in the users' browsers
    /// (D0076), so the node holds none.
    pub fn start(config: Config) -> Result<Arc<Engine>, String> {
        std::fs::create_dir_all(&config.data_dir)
            .map_err(|err| format!("{}: {err}", config.data_dir.display()))?;
        let key = signing::load_or_create(&config.data_dir.join("node.key"))?;
        // 32 random bytes in the key file format: unpadded base64url, mode 0600.
        let login_secret =
            signing::load_or_create(&config.data_dir.join("login.secret"))?.to_bytes();
        let (login_key, pepper_key) = users::derive_keys(&login_secret);
        let local = local::load(&config.data_dir)?;
        let subscribed = filters::load(&config)?;
        let peers_file = config.data_dir.join("peers.json");
        let saved = peers::load_saved(&peers_file)?;
        let runtime = config
            .peers
            .iter()
            .map(|peer| peers::PeerRuntime::new(peers::weight_of(peer.trust, &config)))
            .collect();
        Ok(Arc::new(Engine {
            index_search_url: config.index_url.join("search").map_err(|e| e.to_string())?,
            verify_url: config
                .crawler_url
                .join("verify")
                .map_err(|e| e.to_string())?,
            // No redirects: a peer could otherwise point the engine at its own user API or at
            // any address the engine reaches. The index and the crawler never redirect.
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| e.to_string())?,
            public_key: signing::encode_key(&key.verifying_key()),
            key,
            login_key,
            pepper_key,
            user_filters: RwLock::new(user_filters::load(&config, &subscribed)?),
            filters: RwLock::new(subscribed),
            peer_filters: Mutex::default(),
            peer_filter_fetches: RateLimiter::direct(
                governor::Quota::with_period(config.peer_filter_fetch)
                    .expect("MYRIAD_PEER_FILTER_FETCH_SECS is at least 1"),
            ),
            local: Mutex::new(local),
            local_dirty: Default::default(),
            local_wake: Default::default(),
            local_written: Mutex::default(),
            in_flight: Mutex::default(),
            events: Mutex::default(),
            peers_file,
            saved: Mutex::new(saved),
            runtime: Mutex::new(runtime),
            cache: Mutex::default(),
            refetches: Mutex::default(),
            nonces: Mutex::default(),
            per_key: RateLimiter::keyed(config.rate_per_key),
            per_ip: RateLimiter::keyed(config.rate_per_ip),
            unknown_keys: RateLimiter::direct(config.rate_unknown_keys),
            account_per_address: RateLimiter::keyed(governor::Quota::per_minute(
                config.account_per_minute,
            )),
            account_per_name: RateLimiter::keyed(users::PER_NAME),
            outside_per_user: RateLimiter::keyed(governor::Quota::per_hour(
                config.outside_fetches_per_user_hour,
            )),
            outside_fetches: RateLimiter::direct(governor::Quota::per_hour(
                config.outside_fetches_per_hour,
            )),
            outside_http: user_filters::outside_client(config.outside_filters_private_hosts),
            started: Instant::now(),
            revocations: Mutex::new(community::load_held(&config)),
            indexes: Mutex::default(),
            hosted: Mutex::default(),
            shares: Mutex::default(),
            pages: Mutex::default(),
            config,
        }))
    }

    /// The subscribed filters now, configured and followed, in that order, each with its local
    /// name as `filter` (`filters::Subscribed::named`).
    pub fn subscriptions(&self) -> Vec<Subscription> {
        let subscribed = self.filters.read().unwrap();
        subscribed.iter().map(filters::Subscribed::named).collect()
    }

    /// The host's own name of the filter this node calls `name`; tags go out under it.
    pub fn host_filter(&self, name: &str) -> Option<String> {
        let (node, own) = (
            self.filters.read().unwrap(),
            self.user_filters.read().unwrap(),
        );
        let filter = node.iter().chain(own.iter()).find(|f| f.name == name);
        filter.map(|f| f.subscription.filter.clone())
    }

    /// Whether this engine is the community root: `MYRIAD_ROOT` names its own key.
    pub fn is_root(&self) -> bool {
        self.config
            .root
            .as_ref()
            .is_some_and(|root| root.key == self.public_key)
    }
}

/// Every minute, drops the rate limiters' idle keys and the expired cached peer answers.
pub async fn sweep_expired(engine: Arc<Engine>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        engine.per_key.retain_recent();
        engine.per_ip.retain_recent();
        engine.account_per_address.retain_recent();
        engine.account_per_name.retain_recent();
        engine.outside_per_user.retain_recent();
        // Expired answers go even when no lookup or insert touches them (D0006).
        let ttl = engine.config.cache_ttl;
        engine
            .cache
            .lock()
            .unwrap()
            .retain(|_, (at, ..)| at.elapsed() < ttl);
        engine.pages.lock().unwrap().drop_expired();
    }
}

#[cfg(test)]
mod tests {
    use crate::testutil::*;

    #[tokio::test]
    async fn no_tagger_key_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let vars = [("MYRIAD_INDEX_URL", "http://127.0.0.1:1")];
        let node = Node::start_in(dir.path(), &vars).await;
        assert!(!dir.path().join("tagger.key").exists());
        // The login secret is private and kept across restarts.
        let secret = (node.engine.login_key, node.engine.pepper_key);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = std::fs::metadata(dir.path().join("login.secret")).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        }
        node.stop().await;
        let restarted = Node::start_in(dir.path(), &vars).await;
        let kept = (restarted.engine.login_key, restarted.engine.pepper_key);
        assert_eq!(kept, secret);
        assert!(!dir.path().join("tagger.key").exists());
    }
}
