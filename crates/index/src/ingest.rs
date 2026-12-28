//! `POST /documents` and `POST /delete`: writes to an index.

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};

use common::{DeleteRequest, IngestDocument};

use crate::blocking::ended;
use crate::routes::Side;

/// `POST /documents`: 204 once the page is in the index writer, not once it is searchable; it
/// is searchable within the commit interval (`MYRIAD_INDEX_COMMIT_INTERVAL_MS`), or sooner when
/// `MYRIAD_INDEX_COMMIT_PAGES` pages are pending.
pub(crate) async fn ingest(
    State(side): State<Side>,
    Json(document): Json<IngestDocument>,
) -> Response {
    let id = match common::canonical_page_id(&document.url) {
        Ok(id) => id,
        Err(err) => return (StatusCode::BAD_REQUEST, err.to_string()).into_response(),
    };
    // Commits fsync, so they run off the async workers.
    let store = side.store;
    write_response(tokio::task::spawn_blocking(move || store.ingest(&id, &document)).await)
}

/// `POST /delete` on the public index (D0053); deleting what is absent is no error.
pub(crate) async fn delete(
    State(side): State<Side>,
    Json(request): Json<DeleteRequest>,
) -> Response {
    let store = side.store;
    write_response(tokio::task::spawn_blocking(move || store.delete(&request)).await)
}

/// 204 for a finished write; 500 for a failed or panicked one, logged without the panic message.
fn write_response(done: Result<tantivy::Result<()>, tokio::task::JoinError>) -> Response {
    match done {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(err)) => {
            tracing::error!("index write failed: {err}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(err) => {
            tracing::error!("index write task {}", ended(&err));
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

#[cfg(test)]
mod tests;
