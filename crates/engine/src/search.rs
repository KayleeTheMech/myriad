//! `GET /search`: the local index merged with the peers' answers.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use common::{PeerOutcome, SearchResponse, SearchResult};

use crate::state::Engine;
use crate::{federation, filters, peers, user_filters, users};

mod pages;

pub use pages::Pages;
use pages::{DEPTH, Key, Merged};

/// Longest query taken, in bytes, from the user and from peers. The index reads at most 32
/// words under 40 bytes each, so a longer query only costs work; without a bound a query over
/// 64 KiB made the index URL too long, and the search failed as 502. Percent-encoded, 8 KiB
/// stays under 24 KiB of URL (D0016).
pub const MAX_QUERY_BYTES: usize = 8192;

/// Bounds a hung index, which would otherwise hold the user's search and the federation answer
/// open indefinitely.
const INDEX_TIMEOUT: Duration = Duration::from_secs(10);

/// Largest search answer taken from the node's index: 100 results with capped texts.
const MAX_INDEX_ANSWER_BYTES: usize = 8 << 20;

#[derive(Deserialize)]
pub struct SearchParams {
    q: String,
    local_only: Option<String>,
    low_trust: Option<String>,
    /// Merged results a page; default 20, at most 100, like the index's `limit`.
    limit: Option<usize>,
    /// The page wanted, from 1 (D0047); later pages come from the first page's merged ranking.
    page: Option<usize>,
    /// Comma-separated label filter names this search favors and disfavors (D0040); with
    /// either, they replace the default roles for this search.
    favor: Option<String>,
    disfavor: Option<String>,
    /// The logged-in user, as the web names them (D0078): their own filters badge and are
    /// choosable in this search only.
    user: Option<String>,
    /// The web's second request for a search it has shown the local results of; it is logged
    /// apart, so that each search counts once.
    follow_up: Option<String>,
}

pub async fn search(
    State(engine): State<Arc<Engine>>,
    Query(params): Query<SearchParams>,
) -> Response {
    if params.q.len() > MAX_QUERY_BYTES {
        return query_too_long();
    }
    let (Some(local_only), Some(low_trust)) = (
        switch(params.local_only.as_deref(), engine.config.local_only),
        switch(params.low_trust.as_deref(), engine.config.low_trust),
    ) else {
        let reason = "local_only and low_trust: true, false, on, off, 1 or 0";
        return (StatusCode::BAD_REQUEST, reason).into_response();
    };
    let user = params.user.as_deref();
    if let Some(user) = user
        && !users::exists(&engine, user).unwrap_or(false)
    {
        return (StatusCode::BAD_REQUEST, "user: not a user of this node").into_response();
    }
    let choice = match filters::choice(
        &user_filters::subscriptions_for(&engine, user),
        params.favor.as_deref(),
        params.disfavor.as_deref(),
    ) {
        Ok(choice) => choice,
        Err(refusal) => return (StatusCode::BAD_REQUEST, refusal).into_response(),
    };
    let size = params.limit.unwrap_or(peers::SHOWN_RESULTS).clamp(1, DEPTH);
    let page = params.page.unwrap_or(1);
    if page == 0 {
        return (StatusCode::BAD_REQUEST, "page: from 1").into_response();
    }
    // Past the deepest page nothing is searched: an empty page without a next one.
    if page > pages::deepest(size) {
        let empty = SearchResponse {
            query: params.q,
            page: Some(page),
            ..SearchResponse::default()
        };
        return Json(empty).into_response();
    }
    let key = Key::new(
        &params.q,
        user,
        (local_only, low_trust),
        choice.as_ref(),
        size,
    );
    // The first page always searches anew; a later one continues its ranking while it is held.
    let held = (page > 1)
        .then(|| engine.pages.lock().unwrap().get(&key))
        .flatten();
    if let Some(merged) = held {
        // Logs record that a search happened, never its text (D0006).
        tracing::info!(page, "search page from the merged ranking");
        let (mut results, _) = merged.page(page, size);
        relabel(&engine, &mut results, user);
        return answer(params.q, &merged, (page, size), results, Vec::new());
    }
    let started = Instant::now();
    // This route serves the node's own users, so the index may let the search use its reserve.
    let mut index_url = with_choice(&engine.index_search_url, choice.as_ref());
    index_url.query_pairs_mut().append_pair("local", "true");
    let sent = filters::sent_filters(&engine, choice.as_ref(), user);
    let (local, (reports, answers)) = tokio::join!(
        query_index(&engine.http, &index_url, &params.q),
        peers::fan_out(&engine, &params.q, &sent, local_only, low_trust),
    );
    // A busy or failed index costs the search its local results, not the peers' answers; only
    // with no peer answering is there nothing to show.
    let (local, local_index) = match local {
        Ok(response) => (response, None),
        Err((outcome, err)) if !answers.is_empty() => {
            tracing::warn!("index request failed, peers' answers only: {err}");
            (SearchResponse::default(), Some(outcome))
        }
        Err((_, err)) => {
            tracing::warn!("index request failed: {err}");
            let reason = "this node's index did not answer, and no peer did";
            return (StatusCode::BAD_GATEWAY, reason).into_response();
        }
    };
    let local_count = local.results.len();
    let low_trust_shown = if low_trust {
        engine.config.low_trust_shown
    } else {
        0
    };
    // Merged once as deep as any page reaches; every page of this search is served from it.
    let (results, low_trust) = peers::merge_deep(
        &engine,
        &params.q,
        local.results,
        &answers,
        (size, DEPTH),
        low_trust_shown,
        choice.as_ref(),
        user_filters::extra(&engine, user),
    );
    let unscored = |merged: Vec<(f64, SearchResult)>| -> Vec<SearchResult> {
        merged.into_iter().map(|(_, result)| result).collect()
    };
    let merged = Arc::new(Merged::new(
        unscored(results),
        unscored(low_trust),
        reports,
        local.or_fallback,
        local.suggestion.clone(),
        local_index,
    ));
    // Logs record that a search happened, never its text (D0006).
    macro_rules! log {
        ($message:literal) => {
            tracing::info!(
                local = local_count,
                peers_answered = answers.len(),
                results = merged.results.len(),
                page,
                ms = started.elapsed().as_millis() as u64,
                $message
            )
        };
    }
    if params.follow_up.is_some() {
        log!("follow-up of a shown search");
    } else {
        log!("search");
    }
    peers::sample(&engine, &params.q, &answers);
    engine
        .pages
        .lock()
        .unwrap()
        .insert(key, Arc::clone(&merged));
    let (results, low_trust) = merged.page(page, size);
    answer(params.q, &merged, (page, size), results, low_trust)
}

/// A held page's labels and blocked marks as of now: a tag or an allowlist entry made since the
/// ranking was merged shows on it, as it would on a new search.
fn relabel(engine: &Engine, results: &mut [SearchResult], user: Option<&str>) {
    let lookup = filters::Lookup::with(engine, user_filters::extra(engine, user));
    for result in results {
        let Ok(page) = common::page_id(&result.url) else {
            continue;
        };
        result.labels = lookup.labels(&page);
        result.blocked &= lookup.blocked(&page);
    }
}

/// One page of `merged` as the search's answer.
fn answer(
    query: String,
    merged: &Merged,
    (page, size): (usize, usize),
    results: Vec<SearchResult>,
    low_trust: Vec<SearchResult>,
) -> Response {
    Json(SearchResponse {
        query,
        results,
        peers: merged.peers.clone(),
        low_trust,
        or_fallback: merged.or_fallback,
        suggestion: merged.suggestion.clone(),
        local_index: merged.local_index,
        unheld: Vec::new(),
        page: Some(page),
        has_next: merged.has_next(page, size),
    })
    .into_response()
}

/// The user's answer to a query over [`MAX_QUERY_BYTES`]; names the limit, never the query.
fn query_too_long() -> Response {
    let message = format!("query longer than {MAX_QUERY_BYTES} bytes");
    (StatusCode::BAD_REQUEST, message).into_response()
}

/// The node's own index answering `query`, for the user's search and for federation requests.
/// A failure is `timeout` when the index did not answer in [`INDEX_TIMEOUT`], else `error`
/// (a busy index's 503 included), with the reason to log, which never holds the query.
pub async fn query_index(
    http: &reqwest::Client,
    search_url: &reqwest::Url,
    query: &str,
) -> Result<SearchResponse, (PeerOutcome, String)> {
    let mut url = search_url.clone();
    url.query_pairs_mut()
        .append_pair("q", query)
        .append_pair("limit", &federation::MAX_RESULTS.to_string());
    // The URL carries the query, which must never reach logs (D0006).
    let response = http
        .get(url)
        .timeout(INDEX_TIMEOUT)
        .send()
        .await
        .map_err(|err| {
            let outcome = if err.is_timeout() {
                PeerOutcome::Timeout
            } else {
                PeerOutcome::Error
            };
            (outcome, err.without_url().to_string())
        })?;
    let status = response.status();
    peers::read_json(response, MAX_INDEX_ANSWER_BYTES)
        .await
        .ok_or_else(|| {
            let reason = format!("index answered {status}, or not a search answer within the cap");
            (PeerOutcome::Error, reason)
        })
}

/// The index's search URL carrying a search's favor and disfavor choice, for the index to apply
/// its multipliers to those filters instead of the configured ones (slice B protocol).
pub(crate) fn with_choice(
    search_url: &reqwest::Url,
    choice: Option<&filters::Choice>,
) -> reqwest::Url {
    let mut url = search_url.clone();
    if let Some(choice) = choice {
        url.query_pairs_mut()
            .append_pair("favor", &choice.favor.join(","))
            .append_pair("disfavor", &choice.disfavor.join(","));
    }
    url
}

/// A per-query switch; absent means the node default. `on` is what an HTML checkbox sends.
fn switch(value: Option<&str>, default: bool) -> Option<bool> {
    match value {
        None => Some(default),
        Some("true" | "1" | "on") => Some(true),
        Some("false" | "0" | "off") => Some(false),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests;
