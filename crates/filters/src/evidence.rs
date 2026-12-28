//! Evidence for verdicts and culls from the hosting node's engine (its own index and its
//! high-trust peers) and its crawler (D0055), gathered before each release build in
//! batches, so no request matches one tag (D0007).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;
use std::time::Duration;

use common::federation::MAX_EVIDENCE_BODY_BYTES;
use common::limits::{BodyError, read_bounded};
use common::{Evidence, EvidenceRequest, VerifyOutcome, VerifyRequest};

use crate::rules;
use crate::state::Filters;

/// Ids per `POST /evidence`, the engine's cap.
const KNOWN_BATCH: usize = 1_000;
/// Pages fetched per domain before its cull.
pub const SAMPLE_PAGES: usize = 5;

/// Asks the engine which voted pages a node other than their voters' holds, and fetches a sample
/// of each domain whose cull waits for one. A failure is logged and leaves the evidence as it
/// was, so the verdicts and culls it would allow wait for the next release.
pub async fn gather(filters: &Arc<Filters>) {
    gather_within(filters, Duration::from_secs(120)).await;
}

/// [`gather`] with `timeout` per request. A transport failure (no answer in time, a refused or
/// broken connection) ends a service's round, so a stuck node costs one timeout, not one per page.
async fn gather_within(filters: &Arc<Filters>, timeout: Duration) {
    let config = &filters.config;
    if config.evidence_engine_url.is_none() && config.evidence_crawler_url.is_none() {
        return;
    }
    let http = common::client::internal(timeout);
    if let Some(engine) = &config.evidence_engine_url {
        let mut unheld = BTreeSet::new();
        for (issuers, ids) in unknown_tallies(filters) {
            let mut found = Vec::new();
            let asked = known_in_batches(&http, engine, &ids, &issuers, &mut found).await;
            let keys = found.iter().map(|id| rules::evidence_key(id, &issuers));
            filters.crawled.lock().unwrap().extend(keys);
            if let Err(err) = asked {
                tracing::warn!("asking the engine for crawled pages failed: {err}");
                break;
            }
            let found: HashSet<&String> = found.iter().collect();
            unheld.extend(ids.iter().filter(|id| !found.contains(id)).cloned());
        }
        log_refusals(
            "page verdict refused: no other node's index or high-trust peer holds",
            unheld,
        );
    }
    if let Some(crawler) = &config.evidence_crawler_url {
        let mut unconfirmed = BTreeSet::new();
        'domains: for (domain, pages) in unsampled_domains(filters) {
            let sample = sample(pages, SAMPLE_PAGES);
            let mut held = 0;
            for id in &sample {
                match fetched(&http, crawler, id).await {
                    Ok(true) => held += 1,
                    Ok(false) => {}
                    Err(()) => {
                        tracing::warn!("asking the crawler to fetch a sample failed");
                        break 'domains;
                    }
                }
            }
            if confirms(held, sample.len()) {
                let mut state = filters.state.lock().unwrap();
                if let Some(slop) = state.iter_mut().find(|filter| filter.name == rules::SLOP) {
                    slop.culls.confirmed.insert(domain);
                    slop.dirty = true;
                }
            } else {
                unconfirmed.insert(format!("{domain} ({held}/{})", sample.len()));
            }
        }
        log_refusals(
            "domain cull refused: the sample fetch did not hold enough pages",
            unconfirmed,
        );
    }
}

/// Ids named in one refusal line; the rest are only counted.
const LOGGED_REFUSALS: usize = 5;

/// One info line per release for `what`: the count and the first [`LOGGED_REFUSALS`] ids.
fn log_refusals(what: &str, ids: BTreeSet<String>) {
    if ids.is_empty() {
        return;
    }
    let first: Vec<&str> = ids
        .iter()
        .take(LOGGED_REFUSALS)
        .map(String::as_str)
        .collect();
    tracing::info!(
        "{what}: {} (first {}: {})",
        ids.len(),
        first.len(),
        first.join(", ")
    );
}

/// Whether `held` pages of a sample of `size` confirm a cull: at least three in five.
pub fn confirms(held: usize, size: usize) -> bool {
    size > 0 && held * 5 >= size * 3
}

/// Pending page tallies that reach a majority without evidence yet, grouped by the issuers of
/// their votes, so one request asks about every id with the same nodes to leave out.
fn unknown_tallies(filters: &Filters) -> BTreeMap<BTreeSet<String>, Vec<String>> {
    let crawled = filters.crawled.lock().unwrap().clone();
    let state = filters.state.lock().unwrap();
    let mut groups: BTreeMap<BTreeSet<String>, Vec<String>> = BTreeMap::new();
    for filter in state.iter() {
        for id in filter.pending.keys().filter(|id| id.starts_with("page:")) {
            let issuers = rules::tally_issuers(filter, id);
            if crawled.contains(&rules::evidence_key(id, &issuers))
                || rules::majority(filter, id, &filters.config).is_none()
            {
                continue;
            }
            groups.entry(issuers).or_default().push(id.clone());
        }
    }
    for ids in groups.values_mut() {
        ids.sort();
        ids.dedup();
    }
    groups
}

/// Asks the engine about `ids` in batches of at most [`KNOWN_BATCH`], adding the ids held
/// elsewhere to `found`, up to the first failure. A batch whose body would pass the engine's
/// [`MAX_EVIDENCE_BODY_BYTES`] (or that it refuses with 413), or whose answer passes
/// [`MAX_IDS_ANSWER_BYTES`], is asked in halves: the body grows with the ids' JSON escaping and
/// the answer's `by` with the peers the engine names, which only the engine knows, so no fixed
/// batch size fits every legal request and answer.
async fn known_in_batches(
    http: &reqwest::Client,
    engine: &str,
    ids: &[String],
    exclude: &BTreeSet<String>,
    found: &mut Vec<String>,
) -> Result<(), String> {
    let mut batches: Vec<&[String]> = ids.chunks(KNOWN_BATCH).rev().collect();
    while let Some(batch) = batches.pop() {
        match known_elsewhere(http, engine, batch, exclude).await? {
            Some(known) => found.extend(known),
            None if batch.len() > 1 => {
                let (first, second) = batch.split_at(batch.len() / 2);
                batches.extend([second, first]);
            }
            None => return Err("too large for a single id".into()),
        }
    }
    Ok(())
}

/// The engine's `POST /evidence` (D0055): which of `ids` (`page:` form) the node's own
/// index or a high-trust peer other than `exclude` holds. Asked without `page:`, as indexes
/// key pages; answered in the same form. `None` when the request or the answer is too large.
async fn known_elsewhere(
    http: &reqwest::Client,
    engine: &str,
    ids: &[String],
    exclude: &BTreeSet<String>,
) -> Result<Option<Vec<String>>, String> {
    let ask = EvidenceRequest {
        ids: ids
            .iter()
            .map(|id| id["page:".len()..].to_owned())
            .collect(),
        exclude: exclude.iter().cloned().collect(),
    };
    let body = serde_json::to_vec(&ask).expect("derived Serialize");
    if body.len() > MAX_EVIDENCE_BODY_BYTES {
        return Ok(None);
    }
    let response = http
        .post(format!("{engine}/evidence"))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|err| err.without_url().to_string())?;
    match response.status() {
        reqwest::StatusCode::PAYLOAD_TOO_LARGE => return Ok(None),
        status if !status.is_success() => return Err(format!("status {status}")),
        _ => {}
    }
    let body = match read_bounded(response, MAX_IDS_ANSWER_BYTES).await {
        Ok(body) => body,
        Err(BodyError::TooLarge(_)) => return Ok(None),
        Err(err) => return Err(err.to_string()),
    };
    let answer: Evidence = serde_json::from_slice(&body).map_err(|err| err.to_string())?;
    Ok(Some(
        answer
            .known
            .into_iter()
            .map(|id| format!("page:{id}"))
            .collect(),
    ))
}

/// Domains the next build holds for review for want of a sample, with their slop pages.
fn unsampled_domains(filters: &Filters) -> BTreeMap<String, Vec<String>> {
    let crawled = filters.crawled();
    let mut next = filters.state.lock().unwrap().clone();
    rules::sign_verdicts(
        &mut next,
        &filters.config,
        crawled.as_ref(),
        filters.today(),
    );
    let held = rules::culls(&next, &filters.config).held;
    let mut domains: BTreeMap<String, Vec<String>> = held
        .into_iter()
        .filter(|entry| entry.reason == "cull_unconfirmed")
        .map(|entry| (entry.id, Vec::new()))
        .collect();
    if let Some(slop) = next.iter().find(|filter| filter.name == rules::SLOP) {
        for (id, verdict) in &slop.verdicts {
            let pages = common::domain_of(id)
                .filter(|_| {
                    id.starts_with("page:") && verdict.direction == common::TagDirection::Belongs
                })
                .and_then(|domain| domains.get_mut(&domain));
            if let Some(pages) = pages {
                pages.push(id.clone());
            }
        }
    }
    domains
}

/// `size` of `pages` at random, so a domain cannot prepare the pages it knows are fetched.
fn sample(mut pages: Vec<String>, size: usize) -> Vec<String> {
    let size = size.min(pages.len());
    for i in 0..size {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).expect("operating system random source");
        let j = i + (u64::from_le_bytes(bytes) % (pages.len() - i) as u64) as usize;
        pages.swap(i, j);
    }
    pages.truncate(size);
    pages
}

/// Largest answer of the engine's `/evidence` read; a larger one is asked again in halves
/// ([`known_in_batches`]). One id's answer passes it only with tens of thousands of peers.
const MAX_IDS_ANSWER_BYTES: u64 = 4 * 1024 * 1024;
/// Largest `/verify` answer, one word.
const MAX_VERIFY_ANSWER_BYTES: u64 = 1024;

/// A 2xx answer's body as JSON, refused as soon as it passes `max` bytes: these are the node's
/// own services, but a broken one must not make the filters service buffer without bound.
pub async fn read_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
    max: u64,
) -> Result<T, String> {
    if !response.status().is_success() {
        return Err(format!("status {}", response.status()));
    }
    let body = common::limits::read_bounded(response, max)
        .await
        .map_err(|err| err.to_string())?;
    serde_json::from_slice(&body).map_err(|err| err.to_string())
}

/// Whether the crawler's existence check fetched the `page:` id as a page it would index, over
/// https and then http, as the id does not keep the scheme. `Err` when the crawler could not be
/// reached or stopped answering; an error status or a bad answer is just not a pass.
async fn fetched(http: &reqwest::Client, crawler: &str, id: &str) -> Result<bool, ()> {
    let page = &id["page:".len()..];
    for scheme in ["https", "http"] {
        let request = VerifyRequest {
            url: format!("{scheme}://{page}"),
            terms: String::new(),
            or_fallback: false,
            exists: true,
        };
        let response = http
            .post(format!("{crawler}/verify"))
            .json(&request)
            .send()
            .await
            .map_err(|_| ())?;
        if !response.status().is_success() {
            continue;
        }
        let body = match read_bounded(response, MAX_VERIFY_ANSWER_BYTES).await {
            Ok(body) => body,
            Err(BodyError::TooLarge(_)) => continue,
            Err(_) => return Err(()),
        };
        if serde_json::from_slice::<VerifyOutcome>(&body).ok() == Some(VerifyOutcome::Pass) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests;
