//! The commit timer: ingested pages wait in the writer until a commit makes them searchable.

use std::sync::Arc;
use std::time::Duration;

use crate::blocking::ended;
use crate::store::Store;

/// Commits `store`'s pending pages every `interval`, until a panic poisoned its writer: from
/// then on every commit fails, and `/health` reports it.
pub(crate) async fn commit_every(store: Arc<Store>, interval: Duration) {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let committing = Arc::clone(&store);
        match tokio::task::spawn_blocking(move || committing.commit_pending()).await {
            Ok(Ok(())) => continue,
            Ok(Err(err)) => tracing::error!("index commit failed: {err}"),
            Err(err) => tracing::error!("index commit task {}", ended(&err)),
        }
        if !store.writable() {
            return;
        }
    }
}

/// Logs once when `store`'s free space falls below `warn_bytes`, and once when it recovers; not
/// on every write. Checked every `interval`.
pub(crate) async fn watch_disk(store: Arc<Store>, warn_bytes: u64, interval: Duration) {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut low = false;
    loop {
        ticks.tick().await;
        let Some(free) = store.free_bytes() else {
            continue;
        };
        let now_low = free < warn_bytes;
        if now_low && !low {
            tracing::warn!("disk space is low: {free} bytes free, warning below {warn_bytes}");
        } else if !now_low && low {
            tracing::info!("disk space recovered: {free} bytes free");
        }
        low = now_low;
    }
}

#[cfg(test)]
mod tests {
    use reqwest::StatusCode;

    use super::*;
    use crate::testutil::{page, spawn_stores, until, urls};

    #[tokio::test]
    async fn an_ingested_page_is_not_searchable_until_the_commit_timer_runs() {
        let (node, public, _private, _) = spawn_stores(100).await;
        let status = node
            .ingest("/documents", &page("https://a.test/1", "word"))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(urls(&node, "word").await.is_empty(), "in the writer only");
        tokio::spawn(commit_every(public, Duration::from_millis(50)));
        until(async || urls(&node, "word").await == ["https://a.test/1"]).await;
    }

    #[tokio::test]
    async fn a_poisoned_writer_ends_the_supervised_tasks() {
        let (node, public, _private, _) = spawn_stores(100).await;
        node.ingest("/documents", &page("https://a.test/1", "word"))
            .await;
        public.poison_writer();
        let mut background = tokio::task::JoinSet::new();
        background.spawn(commit_every(Arc::clone(&public), Duration::from_millis(10)));
        let failed = tokio::time::timeout(
            Duration::from_secs(5),
            common::service::first_to_end(background),
        )
        .await
        .expect("the supervisor returned");
        assert_eq!(failed.to_string(), "a background task returned");
    }

    #[tokio::test]
    async fn the_commit_timer_stops_once_a_panic_poisoned_the_writer() {
        let (node, public, _private, _) = spawn_stores(100).await;
        node.ingest("/documents", &page("https://a.test/1", "word"))
            .await;
        public.poison_writer();
        let timer = tokio::spawn(commit_every(Arc::clone(&public), Duration::from_millis(10)));
        tokio::time::timeout(Duration::from_secs(5), timer)
            .await
            .expect("the timer ended")
            .unwrap();
        let health = reqwest::get(format!("{}/health", node.base)).await.unwrap();
        assert_eq!(health.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
