//! Quiet logging of a source that keeps failing (a peer service that is down, a host that does not
//! answer): one warning when it starts failing, a reminder every [`REPEAT`] while it lasts and one
//! info line when it recovers, so an outage of hours does not fill the log.

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Failures in this time after the first call are not warned about: the services start in any
/// order, so a peer that is not up yet is no outage.
pub const GRACE: Duration = Duration::from_secs(60);
/// A failure that lasts is reminded of this often.
pub const REPEAT: Duration = Duration::from_secs(10 * 60);

/// What to log for one failure.
#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    /// Nothing above debug level.
    Quiet,
    /// The first warning for this outage.
    Started,
    /// A reminder; the outage began this long ago.
    Ongoing(Duration),
}

struct Outage {
    since: Instant,
    warned: Option<Instant>,
}

/// The failing sources by key, and when each was last warned about.
pub struct Outages {
    started: Instant,
    grace: Duration,
    repeat: Duration,
    sources: Mutex<HashMap<String, Outage>>,
}

impl Outages {
    /// A tracker whose grace period begins at `started`.
    pub fn new(started: Instant, grace: Duration, repeat: Duration) -> Self {
        Self {
            started,
            grace,
            repeat,
            sources: Mutex::new(HashMap::new()),
        }
    }

    /// Notes a failure of `key` at `now` and says what to log.
    pub fn failed(&self, key: &str, now: Instant) -> Decision {
        let mut sources = self.sources.lock().unwrap();
        let outage = sources.entry(key.to_owned()).or_insert(Outage {
            since: now,
            warned: None,
        });
        if now < self.started + self.grace {
            return Decision::Quiet;
        }
        match outage.warned {
            None => {
                outage.warned = Some(now);
                Decision::Started
            }
            Some(at) if now.duration_since(at) >= self.repeat => {
                outage.warned = Some(now);
                Decision::Ongoing(now.duration_since(outage.since))
            }
            Some(_) => Decision::Quiet,
        }
    }

    /// Notes that `key` works at `now`. Returns how long it was failing if that was warned about,
    /// so the recovery is logged only for an outage that was announced.
    pub fn recovered(&self, key: &str, now: Instant) -> Option<Duration> {
        let outage = self.sources.lock().unwrap().remove(key)?;
        outage.warned?;
        Some(now.duration_since(outage.since))
    }
}

static OUTAGES: LazyLock<Outages> = LazyLock::new(|| Outages::new(Instant::now(), GRACE, REPEAT));

static UNGRACED: LazyLock<Outages> =
    LazyLock::new(|| Outages::new(Instant::now(), Duration::ZERO, REPEAT));

/// Notes a failure of `key` in the process-wide tracker and says what to log. The grace period
/// starts at the first call of either `failure` or [`failure_now`].
pub fn failure(key: &str) -> Decision {
    OUTAGES.failed(key, Instant::now())
}

/// As [`failure`], for a state that is no start-up order (an expired release): no grace period.
pub fn failure_now(key: &str) -> Decision {
    UNGRACED.failed(key, Instant::now())
}

/// How long `key` was failing, if that was warned about; for [`outage_recovered`].
pub fn recovery(key: &str) -> Option<Duration> {
    let now = Instant::now();
    OUTAGES.recovered(key, now).or(UNGRACED.recovered(key, now))
}

/// The words of a warning for `decision`, without the source; `None` for [`Decision::Quiet`].
pub fn line(decision: &Decision, what: &dyn Display, reason: &dyn Display) -> Option<String> {
    match decision {
        Decision::Quiet => None,
        Decision::Started => Some(format!("{what}: {reason}")),
        Decision::Ongoing(since) => Some(format!(
            "{what}: still failing after {} min: {reason}",
            since.as_secs() / 60
        )),
    }
}

#[doc(hidden)]
pub use tracing as __tracing;

/// Logs the failure of `$key` (`$what` names it in the line, `$reason` says why): a warning the
/// first time and every [`REPEAT`] after, debug otherwise. Expands in the caller, so the log
/// target stays the caller's module. Pair it with [`outage_recovered!`], which ends the outage.
#[macro_export]
macro_rules! outage_failed {
    ($key:expr, $what:expr, $reason:expr $(,)?) => {
        $crate::outage_failed!(@log $crate::outage::failure($key), $what, $reason)
    };
    (@log $decision:expr, $what:expr, $reason:expr) => {{
        let (what, reason) = (&$what, &$reason);
        match $crate::outage::line(&$decision, what, reason) {
            Some(line) => $crate::outage::__tracing::warn!("{line}"),
            None => $crate::outage::__tracing::debug!("{what}: {reason}"),
        }
    }};
}

/// As [`outage_failed!`] for a state that is no start-up order: warns at once.
#[macro_export]
macro_rules! outage_failed_now {
    ($key:expr, $what:expr, $reason:expr $(,)?) => {
        $crate::outage_failed!(@log $crate::outage::failure_now($key), $what, $reason)
    };
}

/// Logs at info that `$key` works again, if its failure was warned about.
#[macro_export]
macro_rules! outage_recovered {
    ($key:expr, $what:expr $(,)?) => {
        if let Some(since) = $crate::outage::recovery($key) {
            $crate::outage::__tracing::info!(
                "{}: working again after {} min",
                $what,
                since.as_secs() / 60
            );
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_secs(60);

    fn tracker(start: Instant) -> Outages {
        Outages::new(start, MIN, 10 * MIN)
    }

    #[test]
    fn first_failure_warns_and_repeats_wait_for_the_window() {
        let t0 = Instant::now();
        let outages = tracker(t0);
        let at = |min: u32| t0 + MIN * min;
        assert_eq!(outages.failed("a", at(2)), Decision::Started);
        assert_eq!(outages.failed("a", at(3)), Decision::Quiet);
        assert_eq!(outages.failed("a", at(11)), Decision::Quiet);
        assert_eq!(outages.failed("a", at(12)), Decision::Ongoing(10 * MIN));
        assert_eq!(outages.failed("a", at(13)), Decision::Quiet);
        assert_eq!(outages.failed("b", at(13)), Decision::Started, "own state");
    }

    #[test]
    fn recovery_is_reported_once_and_only_after_a_warning() {
        let t0 = Instant::now();
        let outages = tracker(t0);
        assert_eq!(outages.failed("a", t0 + 2 * MIN), Decision::Started);
        assert_eq!(outages.recovered("a", t0 + 5 * MIN), Some(3 * MIN));
        assert_eq!(outages.recovered("a", t0 + 6 * MIN), None);
        // A new outage warns again.
        assert_eq!(outages.failed("a", t0 + 7 * MIN), Decision::Started);
    }

    #[test]
    fn a_failure_in_the_grace_period_is_quiet_and_its_recovery_too() {
        let t0 = Instant::now();
        let outages = tracker(t0);
        assert_eq!(outages.failed("a", t0 + MIN / 2), Decision::Quiet);
        assert_eq!(outages.recovered("a", t0 + MIN / 2 + MIN / 4), None);
    }

    #[test]
    fn the_warning_text_follows_the_decision() {
        let (what, why) = (&"list x", &"down");
        assert_eq!(line(&Decision::Quiet, what, why), None);
        assert_eq!(
            line(&Decision::Started, what, why).as_deref(),
            Some("list x: down")
        );
        assert_eq!(
            line(&Decision::Ongoing(10 * MIN), what, why).as_deref(),
            Some("list x: still failing after 10 min: down")
        );
    }

    #[test]
    fn a_failure_that_outlasts_the_grace_period_warns_then() {
        let t0 = Instant::now();
        let outages = tracker(t0);
        assert_eq!(outages.failed("a", t0 + MIN / 2), Decision::Quiet);
        assert_eq!(outages.failed("a", t0 + 2 * MIN), Decision::Started);
    }
}
