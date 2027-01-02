mod crawl;
mod extract;
mod net;
mod routes;
#[cfg(test)]
mod search_corpus;
mod seeds;
mod settings;
mod status;
#[cfg(test)]
mod testutil;
mod verify;
mod warnings;

use std::sync::Arc;

use tokio::task::JoinSet;
use url::Url;

use crate::crawl::Crawler;
use crate::net::Scope;
use crate::routes::router;
use crate::settings::startup;
use crate::warnings::warn_about;

const USAGE: &str = "usage: crawler [config]";

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let Some(startup) = common::config::startup("crawler", USAGE, |var| startup(var))
        .map_err(std::io::Error::other)?
    else {
        return Ok(());
    };
    warn_about(&startup.config);
    let shares = !startup.config.shared_seeds.is_empty();
    // Contained seeds are public seeds too.
    let mut seeds = startup.seeds;
    seeds.extend(startup.config.contained_seeds.iter().cloned());
    let crawler = Arc::new(Crawler::new(&startup.index_url, startup.config));
    // Supervised like the crawls: a follower that ends or panics stops the process, so the
    // restart policy brings the crawler back instead of leaving it deaf to block filters.
    let mut background = JoinSet::new();
    // Also without block filters, as the denied domains' pages are deleted through it.
    crawler.purge_denied_domains();
    background.spawn(Arc::clone(&crawler).sync_index());
    if let Some(filters) = startup.filters {
        // Before the crawls, so releases the engine already holds apply from the first request,
        // also when the engine starts later than the crawler.
        crawler.wait_for_engine(&filters).await;
        // Without shared seeds the node takes no part in the split (D0033).
        if shares {
            background.spawn(Arc::clone(&crawler).follow_share(filters.url.clone()));
        }
        background.spawn(Arc::clone(&crawler).follow_engine(filters));
    }
    if crawler.scans(Scope::Public) {
        background.spawn(Arc::clone(&crawler).scan());
    }
    // Before the crawls, so the host seeds' retry stages are written from their first probe.
    background.spawn(Arc::clone(&crawler).persist_state());
    let crawls = spawn_crawls(&crawler, seeds, startup.host_seeds, startup.private_seeds).await;
    let ended = tokio::select! {
        served = common::serve(router(Arc::clone(&crawler)), &startup.bind) => served,
        failed = crawl_failure(crawls) => Err(failed),
        failed = common::service::first_to_end(background) => Err(failed),
    };
    // The last published state, also after a graceful shutdown or a crashed crawl task.
    crawler.flush_state().await;
    ended
}

/// One crawl task per scope that has seeds, a revisit interval or a scan.
async fn spawn_crawls(
    crawler: &Arc<Crawler>,
    seeds: Vec<Url>,
    host_seeds: Vec<[Url; 2]>,
    private_seeds: Vec<Url>,
) -> JoinSet<()> {
    let mut crawls = JoinSet::new();
    for (seeds, host_seeds, scope) in [
        (seeds, host_seeds, Scope::Public),
        (private_seeds, Vec::new(), Scope::Private),
    ] {
        let crawler = Arc::clone(crawler);
        let revisits = crawler.revisit_interval(scope);
        if seeds.is_empty()
            && host_seeds.is_empty()
            && revisits.is_none()
            && !crawler.takes_found(scope)
            && !crawler.has_saved(scope)
        {
            // Marks the scope finished before `/status` is served.
            crawler.crawl(seeds, scope).await;
            continue;
        }
        crawls.spawn(async move {
            // The crawl starts once every host name has answered or given up.
            let mut seeds = seeds;
            seeds.extend(crawler.answering_hosts(host_seeds, scope).await);
            let revisit_interval_s = revisits.map(|interval| interval.as_secs());
            tracing::info!(
                ?scope,
                seeds = seeds.len(),
                revisit_interval_s,
                "crawl started"
            );
            let ingested = crawler.crawl(seeds, scope).await;
            tracing::info!(?scope, ingested, "crawl finished");
        });
    }
    crawls
}

/// Waits for a crawl task to fail, which ends the crawler with a non-zero exit (D0010); crawls
/// that finish leave the server running. Neither the log line nor the error carries the panic
/// message, which can quote anything; `common`'s panic hook logs where it was.
async fn crawl_failure(mut crawls: JoinSet<()>) -> std::io::Error {
    while let Some(ended) = crawls.join_next().await {
        if let Err(err) = ended {
            let what = if err.is_panic() {
                "a crawl task panicked"
            } else {
                "a crawl task was cancelled"
            };
            tracing::error!("{what}");
            return std::io::Error::other(what);
        }
    }
    std::future::pending().await
}
