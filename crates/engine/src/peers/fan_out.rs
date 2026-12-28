//! Asking the peers a query: the fan-out, back-off, the answer cache and answer checks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::task::JoinSet;

use common::{
    FederationAnswer, FederationRequest, FederationResult, FilterId, FiltersReport, FiltersSummary,
    PeerOutcome, PeerReport, SearchFilters, SearchResult, SkipReason, Trust, cut, signing,
};

use super::http::{Failure, Refused, signed_request};
use super::peer_state::{expected_key, is_suspended, persist, saved_key, trust, unix_now};
use crate::federation::MAX_RESULTS;
use crate::state::Engine;

pub(super) const FIRST_BACKOFF: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(3600);
/// How long a peer that answered 429 is left alone; its per-key bucket refills in seconds.
pub(super) const RATE_LIMIT_PAUSE: Duration = Duration::from_secs(10);
/// Larger peer answers are an error; 100 results with capped snippets need a fraction of it.
pub(super) const MAX_ANSWER_BYTES: usize = 1 << 20;
/// Peer titles and URLs reach the results page and the re-fetch check, so they are bounded like
/// snippets. Longer URLs are dropped rather than cut, since a cut URL names another page.
pub(super) const MAX_TITLE_CHARS: usize = 200;
pub(super) const MAX_URL_BYTES: usize = 2048;

/// Answers the cache holds at most; the oldest goes first. An answer of 100 hits is about
/// 50 KB (350 KB at the longest titles, URLs and snippets), so about 50 MB. At the default
/// 10-minute lifetime that is about 330 queries to three peers.
pub(super) const MAX_CACHE_ENTRIES: usize = 1000;

/// Peer answers by [`CacheKey`], with the time they arrived, the OR-fallback flag and the peer's
/// report on the filters sent. Unscreened, so a later release or allowlist entry applies to them
/// too.
pub type Cache = HashMap<CacheKey, (Instant, Vec<Hit>, bool, Option<FiltersReport>)>;

/// The query, the peer index and the digest of the filters sent ([`digest`]), none for a peer
/// sent none: an answer ranked by one search's filters never serves another's.
pub type CacheKey = (String, usize, Option<[u8; 32]>);

/// A checked peer result.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub rank: u32,
    pub result: SearchResult,
}

pub struct Answer {
    pub peer: usize,
    pub hits: Vec<Hit>,
    /// The peer's index fell back to OR; its re-fetch check passes any stem (D0064).
    pub or_fallback: bool,
    /// False for answers from the cache, which are not sampled again.
    pub fresh: bool,
}

/// A peer's checked hits, whether its index fell back to OR, and its report on the filters sent.
type Checked = (Vec<Hit>, bool, Option<FiltersReport>);

/// Asks every peer the switches allow, in parallel, within the timeouts. High-trust peers get
/// the search's `filters` too (D0062), the others the query alone. Returns the report for every
/// configured peer and the answers in configuration order.
pub async fn fan_out(
    engine: &Arc<Engine>,
    query: &str,
    filters: &SearchFilters,
    local_only: bool,
    low_trust: bool,
) -> (Vec<PeerReport>, Vec<Answer>) {
    let peers = &engine.config.peers;
    let mut outcomes = vec![PeerOutcome::NotAsked; peers.len()];
    let mut summaries: Vec<Option<FiltersSummary>> = vec![None; peers.len()];
    let mut answers = Vec::new();
    let mut tasks = JoinSet::new();
    let deadline = tokio::time::Instant::now()
        + engine
            .config
            .peer_timeout
            .min(engine.config.federation_timeout);
    let filters_digest = digest(filters);
    for (i, outcome) in outcomes.iter_mut().enumerate() {
        let trust = trust(engine, i);
        if local_only || (trust == Trust::Low && !low_trust) {
            continue;
        }
        if is_suspended(engine, i) {
            *outcome = PeerOutcome::Suspended;
            continue;
        }
        let sent = (trust == Trust::High).then_some(filters);
        let key = (query.to_owned(), i, sent.map(|_| filters_digest));
        if let Some((hits, or_fallback, report)) = cached(engine, &key) {
            summaries[i] = sent.map(|sent| summary(sent, report.as_ref()));
            *outcome = PeerOutcome::Answered;
            answers.push(Answer {
                peer: i,
                hits,
                or_fallback,
                fresh: false,
            });
            continue;
        }
        {
            // The search goes without a peer that is backing off or whose bucket is empty, so a
            // flood of searches here never earns a 429 that mutes the peer for everyone.
            let mut runtime = engine.runtime.lock().unwrap();
            let state = &mut runtime[i];
            let now = Instant::now();
            if state.retry_at.is_some_and(|at| at > now)
                || !state.take_search_token(engine.config.peer_search_rate, now)
            {
                *outcome = PeerOutcome::BackingOff;
                continue;
            }
        }
        // Stays an error if the task panics.
        *outcome = PeerOutcome::Error;
        let (engine, sent) = (engine.clone(), sent.cloned());
        tasks.spawn(async move {
            let asked = request(&engine, i, &key.0, sent.as_ref());
            let answer = tokio::time::timeout_at(deadline, asked).await;
            (key, sent, answer)
        });
    }

    while let Some(joined) = tasks.join_next().await {
        let Ok((key, sent, answer)) = joined else {
            continue;
        };
        let i = key.1;
        let outcome = settle(engine, key, sent, answer, &mut summaries[i], &mut answers);
        engine.runtime.lock().unwrap()[i].last_outcome = Some((outcome, unix_now()));
        outcomes[i] = outcome;
    }
    answers.sort_by_key(|answer| answer.peer);
    (peer_reports(engine, outcomes, summaries), answers)
}

/// What a peer's `answer` came to: the peer's backoff follows it, a good answer joins `answers`
/// and the cache, and a peer that was sent filters gets its `summary`.
fn settle(
    engine: &Engine,
    key: CacheKey,
    sent: Option<SearchFilters>,
    answer: Result<Result<Checked, Failure>, tokio::time::error::Elapsed>,
    summary_of: &mut Option<FiltersSummary>,
    answers: &mut Vec<Answer>,
) -> PeerOutcome {
    let i = key.1;
    match answer {
        Err(_elapsed) => {
            tracing::warn!("peer {} timed out", engine.config.peers[i].url);
            back_off(engine, i);
            PeerOutcome::Timeout
        }
        Ok(Err(Failure::Unreachable)) => {
            back_off(engine, i);
            PeerOutcome::Error
        }
        Ok(Err(Failure::RateLimited)) => {
            rate_limited(engine, i);
            PeerOutcome::Error
        }
        Ok(Err(Failure::Refused(outcome))) => {
            reset_backoff(engine, i);
            outcome
        }
        Ok(Ok((hits, or_fallback, report))) => {
            reset_backoff(engine, i);
            if let Some(sent) = &sent {
                let summary = summary(sent, report.as_ref());
                note_filters(engine, i, &summary);
                *summary_of = Some(summary);
            }
            // A filter the peer was still fetching or its index not yet holding is applied
            // by a later answer, which the cache would hide (plan question 10).
            if !temporary(report.as_ref()) {
                store_in_cache(engine, key, &hits, or_fallback, report);
            }
            answers.push(Answer {
                peer: i,
                hits,
                or_fallback,
                fresh: true,
            });
            PeerOutcome::Answered
        }
    }
}

/// The report for every configured peer, in configuration order.
fn peer_reports(
    engine: &Engine,
    outcomes: Vec<PeerOutcome>,
    summaries: Vec<Option<FiltersSummary>>,
) -> Vec<PeerReport> {
    engine
        .config
        .peers
        .iter()
        .zip(outcomes.into_iter().zip(summaries))
        .enumerate()
        .map(|(i, (peer, (outcome, filters)))| PeerReport {
            url: peer.url.clone(),
            trust: trust(engine, i),
            outcome,
            filters,
        })
        .collect()
}

/// The cache's key part for the filters sent: SHA-256 over the sorted identities of each side,
/// as their order does not change the ranking.
fn digest(filters: &SearchFilters) -> [u8; 32] {
    let sorted = |ids: &[FilterId]| {
        let mut ids = ids.to_vec();
        ids.sort();
        ids
    };
    let canonical = (sorted(&filters.favor), sorted(&filters.disfavor));
    let bytes = serde_json::to_vec(&canonical).expect("derived Serialize of strings");
    Sha256::digest(bytes).into()
}

/// A peer's report on `sent` in counts. Entries naming a filter that was not sent, and repeats,
/// are not counted, so a peer cannot claim more than it was asked.
pub(super) fn summary(sent: &SearchFilters, report: Option<&FiltersReport>) -> FiltersSummary {
    let mut summary = FiltersSummary {
        sent: sent.len(),
        ..FiltersSummary::default()
    };
    let Some(report) = report else {
        return summary;
    };
    let named: HashSet<&FilterId> = sent.all().collect();
    let mut seen: HashSet<&FilterId> = HashSet::new();
    let mut counted = |id| named.contains(id) && seen.insert(id);
    let applied = report.applied.iter().filter(|id| counted(id)).count();
    let mut skipped: BTreeMap<SkipReason, usize> = BTreeMap::new();
    for filter in &report.skipped {
        if counted(&filter.id) {
            *skipped.entry(filter.reason).or_default() += 1;
        }
    }
    summary.applied = Some(applied);
    summary.skipped = skipped;
    summary
}

/// Whether the peer skipped a filter for a reason that passes: a later answer applies it.
fn temporary(report: Option<&FiltersReport>) -> bool {
    report.is_some_and(|report| {
        report.skipped.iter().any(|filter| {
            matches!(
                filter.reason,
                SkipReason::RateLimit | SkipReason::Fetching | SkipReason::NotInIndex
            )
        })
    })
}

/// Keeps peer `i`'s summary for `GET /peers`; logs the counts, and at info when the reasons the
/// peer skips filters for change. Never a filter's name, never the query.
fn note_filters(engine: &Engine, i: usize, summary: &FiltersSummary) {
    let url = &engine.config.peers[i].url;
    tracing::debug!(
        sent = summary.sent,
        applied = ?summary.applied,
        skipped = ?summary.skipped,
        "peer {url} filters"
    );
    let before = engine.runtime.lock().unwrap()[i]
        .last_filters
        .replace(summary.clone());
    let reasons = |summary: Option<&FiltersSummary>| -> Vec<SkipReason> {
        summary.map_or_else(Vec::new, |s| s.skipped.keys().copied().collect())
    };
    if reasons(before.as_ref()) != reasons(Some(summary)) {
        tracing::info!(
            sent = summary.sent,
            applied = ?summary.applied,
            skipped = ?summary.skipped,
            "peer {url} skips filters for other reasons now"
        );
    }
}

/// The checked hits of one peer's answer, its OR-fallback flag and its report on `filters`.
async fn request(
    engine: &Engine,
    i: usize,
    query: &str,
    filters: Option<&SearchFilters>,
) -> Result<Checked, Failure> {
    let peer = &engine.config.peers[i];
    // Bound to the peer's key whenever it is known, so the peer cannot pass the request on
    // (D0070); only the first request to a low-trust peer without a key goes unbound.
    let expected = expected_key(engine, i);
    let asked = signed_request(
        engine,
        i,
        "search",
        expected,
        |stamp| FederationRequest {
            query: query.to_owned(),
            sent_at: stamp.sent_at,
            nonce: stamp.nonce,
            to: stamp.to,
            filters: filters.cloned(),
        },
        MAX_ANSWER_BYTES,
    )
    .await;
    // Every failure is logged at warn with the peer and the reason, never the query, so the
    // default log level shows why a peer did not answer.
    let (key, answer): (_, FederationAnswer) = asked.map_err(|refused| {
        let outcome = match refused {
            // A peer that accepts and then resets the connection is as unreachable as one that
            // refuses it.
            Refused::Unreachable(_) => {
                tracing::warn!("peer {} {refused}", peer.url);
                return Failure::Unreachable;
            }
            // A peer refuses a request bound to a key that is not its own with 421; one that
            // ignores `to` answers and fails the key check, so both report a key mismatch.
            Refused::Status(reqwest::StatusCode::MISDIRECTED_REQUEST) if expected.is_some() => {
                tracing::warn!(
                    "peer {} answered 421: it holds another key than the pinned or saved one",
                    peer.url
                );
                return Failure::Refused(PeerOutcome::KeyMismatch);
            }
            Refused::Status(reqwest::StatusCode::TOO_MANY_REQUESTS) => {
                tracing::warn!("peer {} {refused}", peer.url);
                return Failure::RateLimited;
            }
            Refused::KeyMismatch(_) => PeerOutcome::KeyMismatch,
            Refused::BadSignature => PeerOutcome::BadSignature,
            Refused::Incompatible(_) => PeerOutcome::Incompatible,
            Refused::Status(_) | Refused::Body | Refused::NotAnswer => PeerOutcome::Error,
        };
        tracing::warn!("peer {} {refused}", peer.url);
        Failure::Refused(outcome)
    })?;
    // The expected key may have been saved by a concurrent first answer since the request left.
    {
        let certified = engine.runtime.lock().unwrap()[i].certified;
        let mut saved = engine.saved.lock().unwrap();
        match certified.or_else(|| saved_key(peer, &saved)) {
            Some(expected) if expected != key => {
                tracing::warn!(
                    "peer {} answer signed by {}, not by its pinned or saved key",
                    peer.url,
                    signing::encode_key(&key)
                );
                return Err(Failure::Refused(PeerOutcome::KeyMismatch));
            }
            Some(_) => {}
            None => {
                // Trust on first use (choice 4).
                saved.entry(peer.url.clone()).or_default().key = Some(signing::encode_key(&key));
                persist(engine, &saved);
                tracing::info!("saved key of peer {}", peer.url);
            }
        }
    }
    Ok((
        checked_hits(answer.results, engine.config.snippet_cap),
        answer.or_fallback,
        answer.filters,
    ))
}

/// Drops results with a long URL or without a canonical id and repeats of one page, cuts long
/// titles and snippets. A rank is never better than the result's position, so repeated ranks
/// gain nothing.
pub(super) fn checked_hits(mut results: Vec<FederationResult>, snippet_cap: usize) -> Vec<Hit> {
    results.sort_by_key(|result| result.rank);
    results.truncate(MAX_RESULTS);
    let mut seen = HashSet::new();
    results
        .into_iter()
        .zip(1u32..)
        .filter(|(result, _)| result.url.len() <= MAX_URL_BYTES)
        .filter_map(|(result, position)| {
            let id = common::canonical_page_id(&result.url).ok()?;
            seen.insert(id.clone()).then(|| Hit {
                id,
                rank: result.rank.max(position),
                result: SearchResult {
                    snippet: cut(&result.snippet, snippet_cap).to_owned(),
                    title: cut(&result.title, MAX_TITLE_CHARS).to_owned(),
                    url: result.url,
                    ..SearchResult::default()
                },
            })
        })
        .collect()
}

/// 30 s, doubling up to 1 h. Concurrent failures within one backoff period count once.
fn back_off(engine: &Engine, peer: usize) {
    let now = Instant::now();
    let mut runtime = engine.runtime.lock().unwrap();
    let state = &mut runtime[peer];
    if state.retry_at.is_some_and(|at| at > now) {
        return;
    }
    state.backoff = if state.backoff.is_zero() {
        FIRST_BACKOFF
    } else {
        (state.backoff * 2).min(MAX_BACKOFF)
    };
    state.retry_at = Some(now + state.backoff);
    tracing::warn!(
        "peer {} not asked for {} s",
        engine.config.peers[peer].url,
        state.backoff.as_secs()
    );
}

/// A 429 means the peer's budget for this node is spent, usually by its other requests; a
/// short pause lets it refill without doubling towards an hour.
pub(super) fn rate_limited(engine: &Engine, peer: usize) {
    let mut runtime = engine.runtime.lock().unwrap();
    let state = &mut runtime[peer];
    // Never shortens a longer backoff that a concurrent failure set meanwhile.
    let until = Instant::now() + RATE_LIMIT_PAUSE;
    state.retry_at = Some(state.retry_at.map_or(until, |at| at.max(until)));
    tracing::warn!(
        "peer {} not asked for {} s",
        engine.config.peers[peer].url,
        RATE_LIMIT_PAUSE.as_secs()
    );
}

fn reset_backoff(engine: &Engine, peer: usize) {
    let mut runtime = engine.runtime.lock().unwrap();
    runtime[peer].backoff = Duration::ZERO;
    runtime[peer].retry_at = None;
}

fn cached(engine: &Engine, key: &CacheKey) -> Option<(Vec<Hit>, bool, Option<FiltersReport>)> {
    let mut cache = engine.cache.lock().unwrap();
    match cache.get(key) {
        Some((at, hits, or_fallback, report)) if at.elapsed() < engine.config.cache_ttl => {
            Some((hits.clone(), *or_fallback, report.clone()))
        }
        Some(_) => {
            cache.remove(key);
            None
        }
        None => None,
    }
}

pub(super) fn store_in_cache(
    engine: &Engine,
    key: CacheKey,
    hits: &[Hit],
    or_fallback: bool,
    report: Option<FiltersReport>,
) {
    let ttl = engine.config.cache_ttl;
    if ttl.is_zero() {
        return;
    }
    let mut cache = engine.cache.lock().unwrap();
    cache.retain(|_, (at, ..)| at.elapsed() < ttl);
    if cache.len() >= MAX_CACHE_ENTRIES && !cache.contains_key(&key) {
        let oldest = cache
            .iter()
            .min_by_key(|(_, (at, ..))| *at)
            .map(|(key, _)| key.clone());
        if let Some(oldest) = oldest {
            cache.remove(&oldest);
        }
    }
    cache.insert(key, (Instant::now(), hits.to_vec(), or_fallback, report));
}
