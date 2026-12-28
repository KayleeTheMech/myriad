//! robots.txt (RFC 9309): one fetch per scope and origin, cached for a day.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use texting_robots::Robot;
use tokio::sync::OnceCell;
use url::Url;

use super::activity::InFlight;
use super::fetch::FetchError;
use super::state::{SavedRobots, SavedRules};
use super::urls::stays_in_scope;
use super::{Crawler, KIB, MAX_REDIRECTS};
use crate::net::{self, ROBOTS_TOKEN, Scope};

/// RFC 9309 asks crawlers to parse at least 500 KiB.
const MAX_ROBOTS_BYTES: usize = 500 * KIB;
/// RFC 9309: robots.txt should not be cached for more than 24 hours.
const ROBOTS_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Longest robots.txt text kept for the saved state, and the most text saved in all.
const MAX_SAVED_BYTES_PER_FILE: usize = 64 * KIB;
const MAX_SAVED_BYTES: usize = 4 * 1024 * KIB;

/// One fetch per scope and origin, however many workers ask at once.
pub(super) type RobotsCell = Arc<OnceCell<(Instant, Robots)>>;

/// robots.txt by scope and origin, at most `capacity` origins; the least recently used goes
/// first. A worker still waiting on an evicted origin's cell keeps it; the next asks again.
pub(super) struct RobotsCache {
    capacity: usize,
    /// Each origin's cell and the use count at its last use.
    entries: HashMap<(Scope, String), (RobotsCell, u64)>,
    uses: u64,
}

impl RobotsCache {
    pub(super) fn new(capacity: NonZeroUsize) -> Self {
        Self {
            capacity: capacity.get(),
            entries: HashMap::new(),
            uses: 0,
        }
    }

    /// The origin's cell, a new one if it is missing or expired.
    pub(super) fn cell(&mut self, scope: Scope, origin: &str) -> RobotsCell {
        self.uses += 1;
        let key = (scope, origin.to_owned());
        if !self.entries.contains_key(&key)
            && self.entries.len() >= self.capacity
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(key, _)| key.clone())
        {
            // A scan, but only on a miss, which costs a robots.txt request anyway.
            self.entries.remove(&oldest);
        }
        let (cell, used) = self.entries.entry(key).or_default();
        *used = self.uses;
        if cell
            .get()
            .is_some_and(|(fetched, _)| fetched.elapsed() > ROBOTS_TTL)
        {
            *cell = Arc::default();
        }
        Arc::clone(cell)
    }

    /// The `Crawl-delay` of the origin's cached robots.txt, if any; does not count as a use.
    fn crawl_delay(&self, scope: Scope, origin: &str) -> Option<f32> {
        let (cell, _) = self.entries.get(&(scope, origin.to_owned()))?;
        match cell.get() {
            Some((_, Robots::Rules(robot, _))) => robot.delay,
            _ => None,
        }
    }

    /// `scope`'s fetched files for the saved state, most recently used first and within
    /// `MAX_SAVED_BYTES` of text. Unreachable files and ones without their text are left out.
    pub(super) fn snapshot(&self, scope: Scope, now: u64) -> Vec<SavedRobots> {
        let mut found: Vec<(u64, SavedRobots)> = self
            .entries
            .iter()
            .filter(|((entry_scope, _), _)| *entry_scope == scope)
            .filter_map(|((_, origin), (cell, used))| {
                let (fetched, robots) = cell.get()?;
                let age = fetched.elapsed();
                if age > ROBOTS_TTL {
                    return None;
                }
                let rules = match robots {
                    Robots::AllowAll => SavedRules::AllowAll,
                    Robots::Rules(_, Some(text)) => SavedRules::Rules(text.clone()),
                    Robots::Rules(_, None) | Robots::DisallowAll | Robots::Refused(_) => {
                        return None;
                    }
                };
                let saved = SavedRobots {
                    origin: origin.clone(),
                    fetched_at: now.saturating_sub(age.as_secs()),
                    rules,
                };
                Some((*used, saved))
            })
            .collect();
        found.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
        let mut budget = MAX_SAVED_BYTES;
        found
            .into_iter()
            .map(|(_, saved)| saved)
            .filter(|saved| {
                let bytes = match &saved.rules {
                    SavedRules::AllowAll => 0,
                    SavedRules::Rules(text) => text.len(),
                };
                let fits = bytes <= budget;
                if fits {
                    budget -= bytes;
                }
                fits
            })
            .collect()
    }

    /// Takes the saved files that are within their 24 hours and parse, up to the capacity.
    pub(super) fn restore(&mut self, scope: Scope, saved: &[SavedRobots], now: u64) {
        for entry in saved {
            if self.entries.len() >= self.capacity {
                break;
            }
            let age = now.saturating_sub(entry.fetched_at);
            let Some(fetched) = Instant::now().checked_sub(Duration::from_secs(age)) else {
                continue;
            };
            if age > ROBOTS_TTL.as_secs() {
                continue;
            }
            let robots = match &entry.rules {
                SavedRules::AllowAll => Robots::AllowAll,
                SavedRules::Rules(text) => match Robot::new(ROBOTS_TOKEN, text.as_bytes()) {
                    Ok(robot) => Robots::Rules(robot, Some(text.clone())),
                    Err(_) => continue,
                },
            };
            let cell = Arc::new(OnceCell::new_with(Some((fetched, robots))));
            self.entries
                .insert((scope, entry.origin.clone()), (cell, 0));
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// The text of a robots.txt kept for the saved state, if it is UTF-8 and short enough.
fn savable(body: &[u8]) -> Option<String> {
    std::str::from_utf8(body)
        .ok()
        .filter(|text| text.len() <= MAX_SAVED_BYTES_PER_FILE)
        .map(str::to_owned)
}

#[derive(Debug)]
pub(super) enum Robots {
    AllowAll,
    DisallowAll,
    /// The parsed rules and, if short UTF-8, the text they came from, for the saved state.
    Rules(Robot, Option<String>),
    /// The origin's address is refused, so none of its pages is fetched either.
    Refused(net::Refused),
}

impl Crawler {
    /// The wait between two requests to the URL's host: `MYRIAD_HOST_INTERVAL_MS`, or the
    /// `Crawl-delay` of the origin's cached robots.txt when longer, capped at
    /// `MYRIAD_MAX_CRAWL_DELAY_SECS`. robots.txt itself is fetched before its delay is known.
    pub(super) fn host_interval(&self, url: &Url, scope: Scope) -> Duration {
        let origin = url.origin().ascii_serialization();
        let delay = self.robots.lock().unwrap().crawl_delay(scope, &origin);
        let delay = delay
            // NaN fails the comparison; an infinite delay meets the cap.
            .filter(|secs| *secs > 0.0)
            .map_or(Duration::ZERO, |secs| {
                Duration::try_from_secs_f32(secs).unwrap_or(Duration::MAX)
            });
        self.config
            .host_interval
            .max(delay.min(self.config.max_crawl_delay))
    }

    /// Whether robots.txt of the URL's origin allows it; `Err` if the origin's address is
    /// refused. The cache entry serves later crawls of the scope too, whatever their seeds.
    pub(super) async fn robots_allow(
        &self,
        url: &Url,
        scope: Scope,
        seed_hosts: &HashSet<String>,
        task: &InFlight<'_>,
    ) -> Result<bool, net::Refused> {
        let origin = url.origin().ascii_serialization();
        let cell = self.robots.lock().unwrap().cell(scope, &origin);
        // Waiting on another task's robots.txt fetch is not in flight; that task is, while it
        // is not itself in the per-host interval.
        let init = || async {
            (
                Instant::now(),
                self.fetch_robots(&origin, scope, seed_hosts, task).await,
            )
        };
        let (_, robots) = task.waiting(cell.get_or_init(init)).await;
        match robots {
            Robots::AllowAll => Ok(true),
            Robots::DisallowAll => Ok(false),
            Robots::Rules(robot, _) => Ok(robot.allowed(url.as_str())),
            Robots::Refused(refused) => Err(refused.clone()),
        }
    }

    /// RFC 9309: 4xx allows everything; an unreachable file (5xx, 429, network error, refused
    /// redirect target, too many redirects) disallows everything. Redirect hops of a private
    /// crawl stay on its seed hosts, as page hops do (D0009). A failed request
    /// counts as a fetch error under its own reason (`fetch`), a refused hop as a refusal;
    /// every other way the file is unusable counts once under `robots`.
    async fn fetch_robots(
        &self,
        origin: &str,
        scope: Scope,
        seed_hosts: &HashSet<String>,
        task: &InFlight<'_>,
    ) -> Robots {
        let Ok(mut url) = Url::parse(&format!("{origin}/robots.txt")) else {
            return Robots::DisallowAll;
        };
        let unusable = || {
            if task.crawl {
                self.count_error(scope, |errors| &mut errors.robots);
            }
            Robots::DisallowAll
        };
        let wants_body = |response: &reqwest::Response| response.status().is_success();
        for hop in 0..=MAX_REDIRECTS {
            let fetched = self
                .fetch(&url, scope, MAX_ROBOTS_BYTES, wants_body, task)
                .await;
            self.activity.touch();
            let fetched = match fetched {
                Ok(fetched) => fetched,
                Err(FetchError::Refused(reason)) if hop == 0 => return Robots::Refused(reason),
                Err(err) => {
                    // No URL: re-fetch checks of peer results come through here too.
                    tracing::debug!("robots.txt unreachable: {err}");
                    return Robots::DisallowAll;
                }
            };
            let status = fetched.status;
            if status.is_redirection() {
                let Some(next) = fetched
                    .location
                    .filter(|next| stays_in_scope(next, scope, seed_hosts))
                else {
                    return unusable();
                };
                url = next;
                continue;
            }
            if status.is_success() {
                return Robot::new(ROBOTS_TOKEN, &fetched.body).map_or_else(
                    |_| unusable(),
                    |robot| Robots::Rules(robot, savable(&fetched.body)),
                );
            }
            if status.is_client_error() && status != StatusCode::TOO_MANY_REQUESTS {
                return Robots::AllowAll;
            }
            return unusable();
        }
        unusable()
    }
}
