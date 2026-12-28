//! Bare host names in `MYRIAD_SEEDS`: tried on https, then http, and retried with a backoff.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinSet;
use url::Url;

use super::activity::InFlight;
use super::fetch::{Failure, FetchError};
use crate::net::Scope;

/// Waits before the retries of a host nothing answered on, instead of the next revisit.
pub(super) const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(10),
    Duration::from_secs(30),
    Duration::from_secs(90),
];

/// What a request for a base URL came to.
enum Probe {
    Answered,
    /// Connect or TLS failure: the other scheme is worth a try, and a later round.
    Unreachable,
    /// Refused by the address check, or failed some other way; neither retry helps.
    Failed(String),
}

impl super::Crawler {
    /// The base URL each host answers on, probed at once; a host that never answers is logged
    /// and left out. The hosts saved by an earlier run and still waiting are probed too, from
    /// the retry they had reached, and one that had answered is not probed again. Every host
    /// stays in the saved state until its crawl has started.
    pub(crate) async fn answering_hosts(
        self: &Arc<Self>,
        hosts: Vec<[Url; 2]>,
        scope: Scope,
    ) -> Vec<Url> {
        let mut probes = JoinSet::new();
        let mut answered = Vec::new();
        for seed in self.start_pending(scope, &hosts) {
            let bases = seed.bases.map(|base| Url::parse(&base));
            let [Ok(first), Ok(second)] = bases else {
                continue;
            };
            if let Some(base) = seed
                .answered
                .as_deref()
                .and_then(|base| Url::parse(base).ok())
            {
                answered.push(base);
                continue;
            }
            let crawler = Arc::clone(self);
            probes.spawn(async move {
                let bases = [first, second];
                let base = crawler.answering_base_at(&bases, scope, seed.stage).await;
                let key = bases[0].as_str();
                match &base {
                    Some(base) => crawler.pending_answered(scope, key, base),
                    None => crawler.pending_gave_up(scope, key),
                }
                base
            });
        }
        while let Some(result) = probes.join_next().await {
            if let Ok(Some(base)) = result {
                answered.push(base);
            }
        }
        answered
    }

    /// The first of `bases` that answers with any HTTP status. A connect or TLS failure on both
    /// is retried after each of `seed_retry_delays`; an address refusal or another failure ends
    /// it, as an HTTP status does.
    #[cfg(test)]
    pub(super) async fn answering_base(&self, bases: &[Url; 2], scope: Scope) -> Option<Url> {
        self.answering_base_at(bases, scope, 0).await
    }

    /// [`Self::answering_base`] that has already waited `stage` of the delays, as a seed saved
    /// by an earlier run; each further wait is saved as the seed's stage.
    async fn answering_base_at(&self, bases: &[Url; 2], scope: Scope, stage: usize) -> Option<Url> {
        let mut delays = self.config.seed_retry_delays.iter().skip(stage);
        let mut stage = stage;
        loop {
            for base in bases {
                match self.probe(base, scope).await {
                    Probe::Answered => return Some(base.clone()),
                    Probe::Unreachable => {}
                    Probe::Failed(why) => {
                        tracing::warn!(seed = %base, ?scope, "seed skipped: {why}");
                        return None;
                    }
                }
            }
            let Some(delay) = delays.next() else {
                tracing::warn!(seed = %bases[0], ?scope, "seed skipped: no answer on https or http");
                return None;
            };
            stage += 1;
            self.pending_stage(scope, bases[0].as_str(), stage);
            tokio::time::sleep(*delay).await;
        }
    }

    /// A request for the base's robots.txt, whose body is not read.
    async fn probe(&self, base: &Url, scope: Scope) -> Probe {
        let Ok(robots) = base.join("/robots.txt") else {
            return Probe::Failed("not a base URL".into());
        };
        let task = InFlight::new(&self.activity);
        let fetched = self.fetch(&robots, scope, 0, |_| false, &task).await;
        match fetched {
            Ok(_) => Probe::Answered,
            Err(FetchError::Failed(Failure::Connect | Failure::Tls, why)) => {
                tracing::debug!(seed = %base, "no answer: {why}");
                Probe::Unreachable
            }
            Err(err) => Probe::Failed(err.to_string()),
        }
    }
}
