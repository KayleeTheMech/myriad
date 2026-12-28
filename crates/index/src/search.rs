//! `GET /search`, on the public and the private index.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use common::SearchResponse;

use crate::blocking::ended;
use crate::ranking::Choice;
use crate::routes::Side;

/// Plan default: a peer returns its top 20 (D0004).
const DEFAULT_LIMIT: usize = 20;
const MAX_LIMIT: usize = 100;

/// The search slots of both indexes: the shared ones any search may take, and a reserve only
/// local searches (the private route) may take, after the shared ones.
pub(crate) struct Searches {
    shared: Arc<Semaphore>,
    reserved: Arc<Semaphore>,
}

impl Searches {
    /// `max` slots of which `reserve_percent` per cent (rounded down) are reserved.
    pub(crate) fn new(max: usize, reserve_percent: usize) -> Searches {
        let reserved = max * reserve_percent / 100;
        Searches {
            shared: Arc::new(Semaphore::new(max - reserved)),
            reserved: Arc::new(Semaphore::new(reserved)),
        }
    }

    /// A free slot, or none. A local search takes a shared slot first, so the reserve stays free.
    pub(crate) fn take(&self, local: bool) -> Option<OwnedSemaphorePermit> {
        let shared = Arc::clone(&self.shared).try_acquire_owned().ok();
        match (shared, local) {
            (Some(permit), _) => Some(permit),
            (None, true) => Arc::clone(&self.reserved).try_acquire_owned().ok(),
            (None, false) => None,
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct SearchParams {
    q: String,
    limit: Option<usize>,
    /// The search's own favor and disfavor filters, comma-separated names (item 7 slice B); the
    /// engine sends both or neither. Either present makes a choice, the other then empty.
    favor: Option<String>,
    disfavor: Option<String>,
    /// Set by the engine on its own user's search, which may then use the reserve. The index is
    /// reachable only by its own engine, which never sets this on a peer's search
    /// (`POST /federation/search`), so no peer can claim it.
    #[serde(default)]
    local: bool,
}

/// `GET /search`: the top results for `q`, ranked by the filters the index holds when the side
/// has a ranking.
pub(crate) async fn search(
    State(side): State<Side>,
    Query(params): Query<SearchParams>,
) -> Response {
    // Full: refused at once, so searches cannot pile up on the blocking pool; the caller may
    // retry. The permit moves into the task, so it is held for as long as the work runs.
    let Some(permit) = side.searches.take(side.local || params.local) else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            [(header::RETRY_AFTER, "1")],
        )
            .into_response();
    };
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT);
    let choice = params.choice();
    let mut unheld = Vec::new();
    if let (Some(choice), Some(ranking)) = (&choice, &side.ranking) {
        unheld = ranking.unheld(choice);
        if !unheld.is_empty() {
            // No release of these yet, or the engine's subscriptions changed since the last poll.
            tracing::debug!(
                "search chose filters the index does not hold: {}",
                unheld.join(", ")
            );
        }
    }
    let query = params.q;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let ranking = side.ranking.as_deref();
        let found = side
            .store
            .search_with(&query, limit, ranking, choice.as_ref())
            .and_then(|(results, or_fallback)| {
                let suggestion = if side.did_you_mean {
                    let matching = if or_fallback { 0 } else { results.len() };
                    side.store.suggest(&query, matching)?
                } else {
                    None
                };
                Ok((results, or_fallback, suggestion))
            });
        (query, found)
    });
    // Errors are logged without the query (D0006).
    match task.await {
        Ok((query, Ok((results, or_fallback, suggestion)))) => Json(SearchResponse {
            query,
            results,
            or_fallback,
            suggestion,
            unheld,
            ..SearchResponse::default()
        })
        .into_response(),
        Ok((_, Err(err))) => {
            tracing::error!("search failed: {err}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(err) => {
            tracing::error!("search task {}", ended(&err));
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

impl SearchParams {
    fn choice(&self) -> Option<Choice> {
        if self.favor.is_none() && self.disfavor.is_none() {
            return None;
        }
        let names = |value: &Option<String>| {
            value
                .iter()
                .flat_map(|value| value.split(','))
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
                .collect()
        };
        Some(Choice {
            favor: names(&self.favor),
            disfavor: names(&self.disfavor),
        })
    }
}

#[cfg(test)]
mod tests;
