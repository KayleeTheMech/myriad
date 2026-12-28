//! Re-fetch checks: sampling a peer's answer against the crawler and adjusting its weight.

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{VerifyOutcome, VerifyRequest};

use super::fan_out::Answer;
use super::http::read_json;
use super::peer_state::{is_suspended, persist, trust, unix_now, weight_of};
use crate::state::Engine;

const FAILS_TO_SUSPEND: u32 = 3;
/// Bounds a hung crawler only: one check may take robots.txt plus six hops of up to 90 s each,
/// plus per-host waits (D0009). A timeout counts as unverifiable.
const VERIFY_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Checks one random result of each fresh peer answer against the crawler, after the user's
/// answer, within `MYRIAD_REFETCH_PER_MIN` (choice 8).
pub fn sample(engine: &Arc<Engine>, query: &str, answers: &[Answer]) {
    for answer in answers.iter().filter(|a| a.fresh && !a.hits.is_empty()) {
        if !take_refetch_slot(engine) {
            continue;
        }
        let pick = getrandom::u32().unwrap_or(0) as usize % answer.hits.len();
        let request = VerifyRequest {
            url: answer.hits[pick].result.url.clone(),
            terms: query.to_owned(),
            or_fallback: answer.or_fallback,
            exists: false,
        };
        tokio::spawn(verify(engine.clone(), answer.peer, request));
    }
}

/// A fail halves the weight, a pass doubles it up to the trust level's weight; three fails in a
/// row suspend the peer.
pub fn record_outcome(engine: &Engine, peer: usize, outcome: VerifyOutcome) {
    if is_suspended(engine, peer) {
        return;
    }
    let config = &engine.config;
    let cap = weight_of(trust(engine, peer), config);
    let suspend = {
        let mut runtime = engine.runtime.lock().unwrap();
        let state = &mut runtime[peer];
        match outcome {
            VerifyOutcome::Pass => {
                state.weight = (state.weight * 2.0).min(cap);
                state.fails_in_row = 0;
                false
            }
            VerifyOutcome::Fail => {
                state.weight /= 2.0;
                state.fails_in_row += 1;
                if state.fails_in_row >= FAILS_TO_SUSPEND {
                    // After the suspension the peer starts again at its trust level's weight.
                    state.weight = cap;
                    state.fails_in_row = 0;
                    true
                } else {
                    false
                }
            }
            VerifyOutcome::Unverifiable => false,
        }
    };
    if suspend {
        let url = &config.peers[peer].url;
        {
            let mut saved = engine.saved.lock().unwrap();
            saved.entry(url.clone()).or_default().suspended_until =
                Some(unix_now() + config.suspend_secs);
            persist(engine, &saved);
        }
        engine
            .cache
            .lock()
            .unwrap()
            .retain(|(_, i, _), _| *i != peer);
        tracing::warn!("peer {url} suspended after {FAILS_TO_SUSPEND} failed re-fetch checks");
    }
}

/// Sliding one-minute window, so no minute ever sees more than the limit.
fn take_refetch_slot(engine: &Engine) -> bool {
    let now = Instant::now();
    let mut started = engine.refetches.lock().unwrap();
    while started
        .front()
        .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60))
    {
        started.pop_front();
    }
    if started.len() < engine.config.refetch_per_min {
        started.push_back(now);
        true
    } else {
        false
    }
}

async fn verify(engine: Arc<Engine>, peer: usize, request: VerifyRequest) {
    let sent = engine
        .http
        .post(engine.verify_url.clone())
        .timeout(VERIFY_TIMEOUT)
        .json(&request)
        .send()
        .await;
    let outcome = match sent {
        Ok(response) => read_json(response, 4 * 1024).await,
        Err(err) => {
            tracing::warn!("verify request failed: {}", err.without_url());
            None
        }
    };
    let outcome = outcome.unwrap_or(VerifyOutcome::Unverifiable);
    record_outcome(&engine, peer, outcome);
}
