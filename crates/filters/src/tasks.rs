//! The background tasks: the store writer, the release timer, the per-IP limiter's cleanup and
//! the root's revocation poll.

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinSet;

use common::outage::{Decision, Outages};

use crate::community;
use crate::holders;
use crate::release;
use crate::state::Filters;

/// The key of the store writer's failures in its outage tracker.
const STORE_WRITE: &str = "store write";

/// Writes the store every second and builds releases every `MYRIAD_RELEASE_INTERVAL_SECS`.
/// Every task is an endless loop, so the caller waits on the set with
/// `common::service::first_to_end`; dropping it stops the tasks.
pub fn spawn_tasks(filters: &Arc<Filters>) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    let batches = filters.clone();
    tasks.spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        // A failing disk is no start-up order: no grace, a reminder every minute.
        let failures = Outages::new(Instant::now(), Duration::ZERO, Duration::from_secs(60));
        loop {
            tick.tick().await;
            let filters = batches.clone();
            match tokio::task::spawn_blocking(move || filters.persist()).await {
                Ok(Ok(())) => {
                    if let Some(since) = failures.recovered(STORE_WRITE, Instant::now()) {
                        tracing::info!("vote store writes work again after {} s", since.as_secs());
                    }
                }
                Ok(Err(err)) => match failures.failed(STORE_WRITE, Instant::now()) {
                    Decision::Started => tracing::error!("vote store write failed: {err}"),
                    Decision::Ongoing(since) => tracing::error!(
                        "vote store write still failing after {} s: {err}",
                        since.as_secs()
                    ),
                    Decision::Quiet => {}
                },
                // A `JoinError` shows the panic message; the panic hook logged where it was.
                Err(_) => tracing::error!("vote store write panicked"),
            }
        }
    });
    let releases = filters.clone();
    tasks.spawn(async move {
        let interval = releases.config.release_interval;
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        loop {
            tick.tick().await;
            if let Err(err) = release::run_blocking(&releases).await {
                tracing::error!("release failed: {err}");
            }
        }
    });
    let limits = filters.clone();
    tasks.spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            limits.per_ip.retain_recent();
        }
    });
    // Delegations, and so holder orders, come only with the revocation list; without a URL
    // `community::follow` would return at once, which would end the process.
    if filters.config.revocations_url.is_some() {
        tasks.spawn(community::follow(filters.clone()));
        tasks.spawn(holders::watch(filters.clone()));
    }
    tasks
}

#[cfg(test)]
mod tests;
