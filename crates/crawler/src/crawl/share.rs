//! The crawler's part of shared crawl responsibility (D0033, `docs/design-crawl-shares.md`): it
//! offers `MYRIAD_SHARED_SEEDS` to its engine, crawls the seeds of the share the engine answers and
//! keeps out of the sites other nodes own.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use url::Url;

use common::limits::read_bounded;
use common::shares::{CrawlOffer, CrawlShare, MAX_SHARE_BYTES, ROUND_SECS, site_of_host};

use super::Crawler;
use super::urls::domain_key;
use crate::net::Scope;

/// The engine is the node's own service on the same network.
const SHARE_TIMEOUT: Duration = Duration::from_secs(10);

/// What the crawler holds of its share.
#[derive(Default)]
pub(super) struct Share {
    /// Sites other nodes own; the public crawl does not enter them.
    pub(super) elsewhere: Arc<HashSet<String>>,
    /// Shared seeds already handed to the public crawl, so each is queued once.
    pub(super) taken: HashSet<String>,
}

impl Crawler {
    /// The offer this crawler makes: its shared seeds, domain hops, bandwidth and index size.
    pub fn offer(&self) -> CrawlOffer {
        CrawlOffer {
            seeds: self
                .config
                .shared_seeds
                .iter()
                .map(Url::to_string)
                .collect(),
            site_hops: self.config.max_site_hops,
            bandwidth_kib_per_sec: self.config.bandwidth_kib_per_sec.get().into(),
            max_index_pages: self.config.share_max_index_pages,
        }
    }

    /// Posts the offer to the engine's `POST /crawl/share` now and every round after, and takes
    /// each answer. An engine that does not answer leaves the last share in place.
    pub async fn follow_share(self: Arc<Self>, engine_url: String) {
        loop {
            if let Err(err) = self.poll_share(&engine_url).await {
                tracing::warn!("crawl share from the engine: {err}");
            }
            tokio::time::sleep(Duration::from_secs(ROUND_SECS)).await;
        }
    }

    /// One offer and its answer.
    pub(super) async fn poll_share(&self, engine_url: &str) -> Result<(), String> {
        // The index client: no proxy and no redirects, for the node's own services.
        let response = self
            .index
            .post(format!("{engine_url}/crawl/share"))
            .timeout(SHARE_TIMEOUT)
            .json(&self.offer())
            .send()
            .await
            .map_err(|err| err.without_url().to_string())?;
        if !response.status().is_success() {
            return Err(format!("answered {}", response.status()));
        }
        let body = read_bounded(response, MAX_SHARE_BYTES as u64)
            .await
            .map_err(|err| err.to_string())?;
        // Parsed as reqwest parses a body, so no second JSON dependency is needed.
        let share: CrawlShare = reqwest::Response::from(axum::http::Response::new(body))
            .json()
            .await
            .map_err(|err| err.to_string())?;
        self.take_share(share);
        Ok(())
    }

    /// Queues the share's seeds not taken before (crawlable and preferred ones only) and holds
    /// its `elsewhere`; wakes the public crawl, which drops the hosts of newly foreign sites.
    pub(super) fn take_share(&self, share: CrawlShare) {
        let mut held = self.share.lock().unwrap();
        // Only the current share is remembered, so peers rotating their seeds cannot grow the set;
        // a seed that returns is queued again and the frontier drops it if already seen.
        let current: HashSet<&String> = share.seeds.iter().collect();
        held.taken.retain(|seed| current.contains(seed));
        let new: Vec<Url> = share
            .seeds
            .iter()
            .filter(|seed| held.taken.insert((*seed).clone()))
            .filter_map(|seed| Url::parse(seed).ok())
            .collect();
        let new = self.usable_seeds(new, Scope::Public);
        held.elsewhere = Arc::new(share.elsewhere.into_iter().collect());
        drop(held);
        // A seed assigned by the split is an operator's seed, so no volunteered budget applies.
        self.counts
            .lock()
            .unwrap()
            .seed_domains
            .extend(new.iter().filter_map(|url| url.host_str()).map(domain_key));
        self.found.lock().unwrap().extend(new);
        self.found_any.notify_one();
    }

    /// The sites other nodes own, as last answered.
    pub(super) fn elsewhere(&self) -> Arc<HashSet<String>> {
        Arc::clone(&self.share.lock().unwrap().elsewhere)
    }
}

/// Whether `link` is on a site another node owns, unless its host is one of the crawl's own
/// seed hosts, which the operator named.
pub(super) fn owned_elsewhere(
    link: &Url,
    elsewhere: &HashSet<String>,
    seed_hosts: &HashSet<String>,
) -> bool {
    !elsewhere.is_empty()
        && link.host_str().is_some_and(|host| {
            !seed_hosts.contains(host) && elsewhere.contains(&site_of_host(host, link.port()))
        })
}

/// The host names the frontier keys a site's pages by: the site's host, and with `www.`.
pub(super) fn hosts_of(site: &str) -> [String; 2] {
    let host = match site.rsplit_once(':') {
        Some((host, port)) if !site.ends_with(']') && port.bytes().all(|b| b.is_ascii_digit()) => {
            host
        }
        _ => site,
    };
    [host.to_owned(), format!("www.{host}")]
}
