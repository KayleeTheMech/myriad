mod blocking;
mod commit;
mod config;
mod engine_filters;
mod ingest;
mod links;
mod own_filters;
mod pages;
#[cfg(test)]
mod quality;
mod ranking;
mod routes;
mod search;
mod slop;
mod snippet;
mod status;
mod store;
#[cfg(test)]
mod testutil;

use std::sync::Arc;
use std::time::Duration;

use crate::commit::{commit_every, watch_disk};
use crate::config::Config;
use crate::links::Links;
use crate::own_filters::OwnFilters;
use crate::ranking::Ranking;
use crate::routes::router;
use crate::search::Searches;
use crate::slop::SlopCounts;
use crate::store::Store;

/// Longest request to the engine's `/filters` and its files (up to a few MB on the node network).
const ENGINE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the free space is checked for the low-disk log line.
const DISK_CHECK_INTERVAL: Duration = Duration::from_secs(60);

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(config) = common::config::startup("index", "usage: index [config]", |var| {
        Config::from_vars(var)
    })?
    else {
        return Ok(());
    };
    let Config {
        data_dir,
        bind,
        snippet_cap,
        commit_pages,
        commit_interval,
        multipliers: (favor, disfavor, penalty),
        filters,
        anchor_text,
        linking_hosts_boost,
        link_targets,
        did_you_mean,
        url_words,
        max_searches,
        local_search_reserve_percent,
        disk_warn_bytes,
    } = config;
    let ranking = Arc::new(Ranking::new(favor, disfavor, penalty));
    std::fs::create_dir_all(&data_dir)?;
    let slop = Arc::new(SlopCounts::load(&data_dir, Arc::clone(&ranking))?);
    let own = Arc::new(OwnFilters::load(&data_dir)?);
    let open = |name: &str| {
        Store::open(&data_dir.join(name), snippet_cap, commit_pages)
            .map(|store| store.with_url_words(url_words))
    };
    let mut public = open("public")?;
    // The private index never counts links: its pages are no one else's evidence.
    if anchor_text || linking_hosts_boost > 0.0 {
        public = public.with_links(Links::new(anchor_text, linking_hosts_boost, link_targets));
    }
    let public = Arc::new(public);
    let private = Arc::new(open("private")?);
    // Supervised: a commit timer that ends (a poisoned writer) or a panicking follower stops the
    // process, so the restart policy brings the index back.
    let mut background = tokio::task::JoinSet::new();
    for store in [&public, &private] {
        background.spawn(commit_every(Arc::clone(store), commit_interval));
    }
    // Both indexes share the data directory's file system.
    background.spawn(watch_disk(
        Arc::clone(&public),
        disk_warn_bytes,
        DISK_CHECK_INTERVAL,
    ));
    if let Some(filters) = filters {
        // A hung engine must not stall the poll; `poll_local` bounds the whole poll as well.
        let http = common::client::internal(ENGINE_REQUEST_TIMEOUT);
        let follow = engine_filters::follow_engine(
            Arc::clone(&ranking),
            Arc::clone(&public),
            Arc::clone(&own),
            http,
            filters,
        );
        background.spawn(follow);
    }
    let router = router(
        Arc::clone(&public),
        Arc::clone(&private),
        ranking,
        slop,
        own,
        did_you_mean,
        Arc::new(Searches::new(max_searches, local_search_reserve_percent)),
    );
    let served = tokio::select! {
        served = common::serve(router, &bind) => served,
        failed = common::service::first_to_end(background) => Err(failed),
    };
    // Pending pages would be lost with the process.
    for store in [&public, &private] {
        if let Err(err) = store.commit_pending() {
            tracing::error!("index commit at shutdown failed: {err}");
        }
    }
    Ok(served?)
}
