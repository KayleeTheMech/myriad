//! Progress of both crawls for `GET /health` (D0010).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use common::CrawlerActivity;

use super::Crawler;

/// Margin over the server time limit after which a crawler with tasks in flight and no activity
/// counts as stuck (D0010).
const STALL_MARGIN: Duration = Duration::from_secs(30);

/// Progress of both crawls, reported by `GET /health` (D0010).
#[derive(Default)]
pub(super) struct Activity {
    /// Requests sent, response headers and body chunks received, fetches ended, ingests answered.
    pub(super) last: Mutex<Option<Instant>>,
    pub(super) in_flight: AtomicU32,
    pub(super) panicked: AtomicU32,
}

impl Activity {
    pub(super) fn touch(&self) {
        *self.last.lock().unwrap() = Some(Instant::now());
    }
}

/// One fetch task's share of `Activity::in_flight`: counted from its first request to its end,
/// except while it waits in the per-host interval or the bandwidth limit.
pub(super) struct InFlight<'a> {
    activity: &'a Activity,
    counted: AtomicBool,
    /// A crawl's task, whose bytes and fetch errors count in `/status`; a re-fetch check of a
    /// peer result is not a crawl fetch and counts in neither.
    pub(super) crawl: bool,
    /// An existence check of a cull's sample (D0055), which fetches pages a block filter
    /// holds.
    pub(super) past_blocks: bool,
}

impl<'a> InFlight<'a> {
    pub(super) fn new(activity: &'a Activity) -> Self {
        Self {
            activity,
            counted: AtomicBool::new(false),
            crawl: true,
            past_blocks: false,
        }
    }

    /// A re-fetch check (`past_blocks` false) or an existence check (true).
    pub(super) fn check(activity: &'a Activity, past_blocks: bool) -> Self {
        Self {
            activity,
            counted: AtomicBool::new(false),
            crawl: false,
            past_blocks,
        }
    }

    pub(super) fn enter(&self) {
        if !self.counted.swap(true, Ordering::Relaxed) {
            self.activity.in_flight.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn leave(&self) {
        if self.counted.swap(false, Ordering::Relaxed) {
            self.activity.in_flight.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Not in flight during `wait`, except for requests `wait` sends itself; in flight after it
    /// if it was before.
    pub(super) async fn waiting<T>(&self, wait: impl Future<Output = T>) -> T {
        let counted = self.counted.load(Ordering::Relaxed);
        self.leave();
        let out = wait.await;
        if counted {
            self.enter();
        }
        out
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Crawler {
    /// The activity for `GET /health`, and whether the crawler is stuck: tasks in flight and no
    /// activity for longer than the server time limit plus `STALL_MARGIN`.
    pub fn activity(&self) -> (CrawlerActivity, bool) {
        let last = *self.activity.last.lock().unwrap();
        let since = last.map(|last| last.elapsed());
        let in_flight = self.activity.in_flight.load(Ordering::Relaxed);
        let threshold = self.config.server_timeout.saturating_add(STALL_MARGIN);
        let stuck = in_flight > 0 && since.is_some_and(|since| since > threshold);
        let activity = CrawlerActivity {
            last_activity_secs: since.map(|since| since.as_secs()),
            in_flight,
            panicked: self.activity.panicked.load(Ordering::Relaxed),
        };
        (activity, stuck)
    }
}
