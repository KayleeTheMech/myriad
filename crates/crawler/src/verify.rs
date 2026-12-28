use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use common::{VerifyOutcome, VerifyRequest};

use crate::crawl::Crawler;

/// Re-fetch check of a peer result (D0064); 500 if the check
/// panicked. The terms are never logged.
pub(crate) async fn verify(
    State(crawler): State<Arc<Crawler>>,
    Json(request): Json<VerifyRequest>,
) -> Result<Json<VerifyOutcome>, (StatusCode, &'static str)> {
    crawler
        .verify_task(request)
        .await
        .map(Json)
        .ok_or((StatusCode::INTERNAL_SERVER_ERROR, "the check failed"))
}
