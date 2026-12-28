//! `GET /pages` and `POST /pages/known`: what the public index holds, for the crawler and the
//! filters service.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::blocking::ended;
use crate::routes::Side;
use crate::store::MAX_PAGES;

/// Most ids one `POST /pages/known` asks about.
const MAX_KNOWN_IDS: usize = 1_000;

#[derive(Deserialize)]
pub(crate) struct PagesParams {
    /// Unix seconds; absent, every page.
    crawled_before: Option<u64>,
    limit: Option<usize>,
    /// The `crawled_at` and `id` of the last record of the previous answer, both or neither.
    after_crawled_at: Option<u64>,
    after_id: Option<String>,
}

/// `GET /pages` on the public index only (D0028): the committed pages crawled before
/// `crawled_before`, oldest first and by id among equal times, at most `limit` (default and cap
/// `store::MAX_PAGES`). `after_crawled_at` and `after_id` continue past the previous answer, so a
/// crawler reaches the pages behind ones it could not refresh.
pub(crate) async fn pages(State(side): State<Side>, Query(params): Query<PagesParams>) -> Response {
    let after = match (params.after_crawled_at, params.after_id) {
        (Some(at), Some(id)) => Some((at, id)),
        (None, None) => None,
        _ => {
            return (
                StatusCode::BAD_REQUEST,
                "after_crawled_at and after_id go together",
            )
                .into_response();
        }
    };
    let before = params.crawled_before.unwrap_or(u64::MAX);
    let limit = params.limit.unwrap_or(MAX_PAGES).min(MAX_PAGES);
    let task = tokio::task::spawn_blocking(move || {
        let after = after.as_ref().map(|(at, id)| (*at, id.as_str()));
        side.store.pages_before(before, after, limit)
    });
    match task.await {
        Ok(Ok(records)) => Json(records).into_response(),
        Ok(Err(err)) => {
            tracing::error!("page list failed: {err}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(err) => {
            tracing::error!("page list task {}", ended(&err));
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// `POST /pages/known` on the public index only: of the canonical page ids in the body (the
/// form `POST /delete` takes, without `page:`), the committed pages, in the order given; at most
/// 1,000 ids, else 400. The filters service's evidence that a voted page was crawled (D0055).
pub(crate) async fn known(State(side): State<Side>, Json(ids): Json<Vec<String>>) -> Response {
    if ids.len() > MAX_KNOWN_IDS {
        let message = format!("at most {MAX_KNOWN_IDS} ids");
        return (StatusCode::BAD_REQUEST, message).into_response();
    }
    match tokio::task::spawn_blocking(move || side.store.known(&ids)).await {
        Ok(Ok(known)) => Json(known).into_response(),
        Ok(Err(err)) => {
            tracing::error!("known pages failed: {err}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(err) => {
            tracing::error!("known pages task {}", ended(&err));
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests;
