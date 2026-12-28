//! Continuous crawling: the walk through the index's due pages, and the node's own index as
//! the source of them.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use url::Url;

use common::limits::read_bounded;
use common::{DeleteRequest, PageRecord};

use super::Crawler;
use super::counts::unix_now;
use super::fetch::Validators;
use super::frontier::Frontier;
use super::urls::crawlable;
use crate::net::Scope;

/// Pages asked of the index per `GET /pages`, its cap.
const REVISIT_BATCH: usize = 1_000;
/// Cap of a `GET /pages` answer: 1,000 records of URLs up to 2 KB, ids and validators of up to
/// 512 bytes each come to about 3.5 MB.
const MAX_PAGES_ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// Longest wait of an idle continuous crawl before it asks the index for due pages again.
const REVISIT_CHECK_MAX: Duration = Duration::from_secs(60);

/// A page of the index due for its revisit (D0028).
pub(super) struct Revisit {
    /// Canonical page id, as the index keys the page.
    pub(super) id: String,
    pub(super) validators: Validators,
    /// The page was not fetched before in this crawl, so its fetch counts toward the page
    /// limits; a page fetched before counts once.
    pub(super) new_page: bool,
}

/// The revisit schedule of a continuous crawl: what is queued, what was started within the
/// interval, and where the walk through the index's due pages stands.
#[derive(Default)]
pub(super) struct Revisits {
    /// Queued revisits by URL, taken when their fetch starts.
    pub(super) pending: HashMap<String, Revisit>,
    /// Page ids revisited within the interval, with the Unix second the revisit was queued. A
    /// page left unchanged (304) or failing keeps its old `crawled_at` in the index and is
    /// listed again; this keeps it from being fetched again before the interval passes.
    pub(super) started: HashMap<String, u64>,
    /// The `crawled_at` and id of the last page the walk got, for `after_crawled_at` and
    /// `after_id`; `None` starts a walk from the oldest page.
    cursor: Option<(u64, String)>,
    /// When the index is asked again after a walk found nothing due.
    pub(super) next_check: Option<Instant>,
}

impl Revisits {
    /// Queues the due `records` that were not started within the interval; how many.
    pub(super) fn queue(
        &mut self,
        records: Vec<PageRecord>,
        now: u64,
        frontier: &mut Frontier,
    ) -> usize {
        let mut queued = 0;
        for record in records {
            if self.started.contains_key(&record.id) {
                continue;
            }
            let Some(url) = Url::parse(&record.url).ok().and_then(crawlable) else {
                continue;
            };
            let Some(new_page) = frontier.push_revisit(url.clone()) else {
                continue;
            };
            self.started.insert(record.id.clone(), now);
            let validators = Validators {
                etag: record.etag,
                last_modified: record.last_modified,
            };
            let revisit = Revisit {
                id: record.id,
                validators,
                new_page,
            };
            self.pending.insert(url.to_string(), revisit);
            queued += 1;
        }
        queued
    }

    /// When the earliest of `oldest` (the index's oldest pages) is due: its `crawled_at`, or
    /// when its revisit was queued if later, plus `interval` and one second, as a page is due
    /// once its `crawled_at` is older than the interval.
    pub(super) fn next_due(&self, oldest: &[PageRecord], interval: u64) -> Option<u64> {
        oldest
            .iter()
            .map(|record| {
                let started = self.started.get(&record.id).copied().unwrap_or(0);
                record.crawled_at.max(started).saturating_add(interval + 1)
            })
            .min()
    }
}

impl Crawler {
    /// The revisit interval of `scope`'s crawl; the private crawl always finishes.
    pub fn revisit_interval(&self, scope: Scope) -> Option<Duration> {
        self.config
            .revisit_interval
            .filter(|_| scope == Scope::Public)
    }

    /// Queues the next due pages of the index (`GET /pages`, oldest first, through the walk's
    /// cursor) that were not revisited within the interval; how many. Asks again while a full
    /// answer held only such pages; a short answer ends the walk, the next starts from the
    /// oldest page. 0 if the index does not answer.
    pub(super) async fn queue_revisits(
        &self,
        interval: Duration,
        revisits: &mut Revisits,
        frontier: &mut Frontier,
    ) -> usize {
        let now = unix_now();
        let secs = interval.as_secs();
        revisits
            .started
            .retain(|_, at| at.saturating_add(secs) > now);
        let before = now.saturating_sub(secs);
        loop {
            let Some(records) = self
                .index_pages(Some(before), revisits.cursor.as_ref())
                .await
            else {
                return 0;
            };
            let full = records.len() >= REVISIT_BATCH;
            revisits.cursor = records
                .last()
                .map(|last| (last.crawled_at, last.id.clone()));
            let queued = revisits.queue(records, now, frontier);
            if !full {
                revisits.cursor = None;
            }
            if queued > 0 || !full {
                return queued;
            }
        }
    }

    /// Sets `next_revisit_at` from the index's oldest pages and returns how long to wait
    /// before asking for due pages again: until then, or a page ingested from now on comes due
    /// if the index holds none yet; at least a second, at most `REVISIT_CHECK_MAX`.
    pub(super) async fn schedule_check(
        &self,
        interval: Duration,
        revisits: &mut Revisits,
    ) -> Duration {
        let Some(oldest) = self.index_pages(None, None).await else {
            return REVISIT_CHECK_MAX;
        };
        let next = revisits.next_due(&oldest, interval.as_secs());
        self.counts.lock().unwrap().status.public.next_revisit_at = next;
        let wait = next.map_or(interval + Duration::from_secs(1), |at| {
            Duration::from_secs(at.saturating_sub(unix_now()))
        });
        wait.clamp(Duration::from_secs(1), REVISIT_CHECK_MAX)
    }

    /// `GET /pages` of the public index: pages crawled before `before`, oldest first, after
    /// `cursor`, at most `REVISIT_BATCH`; `None`, logged, if the index does not answer.
    async fn index_pages(
        &self,
        before: Option<u64>,
        cursor: Option<&(u64, String)>,
    ) -> Option<Vec<PageRecord>> {
        let mut url = Url::parse(&format!("{}/pages", self.index_url)).ok()?;
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &REVISIT_BATCH.to_string());
            if let Some(before) = before {
                query.append_pair("crawled_before", &before.to_string());
            }
            if let Some((at, id)) = cursor {
                query.append_pair("after_crawled_at", &at.to_string());
                query.append_pair("after_id", id);
            }
        }
        self.index_json(url, MAX_PAGES_ANSWER_BYTES)
            .await
            .map_err(|err| tracing::warn!("pages to revisit from the index: {err}"))
            .ok()
    }

    /// The JSON answer to a `GET` of the node's own index, refused past `max` bytes, so a
    /// broken index cannot make the crawler hold an unbounded body.
    pub(super) async fn index_json<T: serde::de::DeserializeOwned>(
        &self,
        url: Url,
        max: usize,
    ) -> Result<T, String> {
        let response = self
            .index
            .get(url)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| err.without_url().to_string())?;
        let body = read_bounded(response, max as u64)
            .await
            .map_err(|err| err.to_string())?;
        // Parsed as reqwest parses a body, so no second JSON dependency is needed.
        reqwest::Response::from(axum::http::Response::new(body))
            .json()
            .await
            .map_err(|err| err.to_string())
    }

    /// Has the index delete a page that is gone (404 or 410 on its revisit); a failure leaves
    /// it for its next revisit.
    pub(super) async fn delete_gone(&self, id: &str) {
        let request = DeleteRequest {
            pages: vec![id.to_owned()],
            domains: Vec::new(),
        };
        let sent = self
            .index
            .post(format!("{}/delete", self.index_url))
            .json(&request)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status);
        match sent {
            Ok(_) => tracing::debug!(page = id, "gone on its revisit: deleted"),
            Err(err) => tracing::warn!(page = id, "delete failed: {}", err.without_url()),
        }
    }
}
