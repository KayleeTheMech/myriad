//! The public service's own endpoints: `GET /health` (on both ports) and `GET /filters`.

use std::sync::Arc;

use axum::{Json, extract::State, http::StatusCode};

use common::{FilterIndex, Health};

use crate::state::Filters;

/// 503 once a panic poisoned the filters' state or secrets: every route taking them would panic
/// from then on, and only a restart helps, so the failure shows where operators look; else 200.
/// The body is the same.
pub async fn health(State(filters): State<Arc<Filters>>) -> (StatusCode, Json<Health>) {
    let status = if filters.state.is_poisoned() || filters.secrets.is_poisoned() {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    let health = Health {
        service: env!("CARGO_PKG_NAME").to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        crawler: None,
    };
    (status, Json(health))
}

/// `GET /filters`: the filters this service hosts with their metadata, signed by the filters key
/// (D0056).
pub async fn filter_index(State(filters): State<Arc<Filters>>) -> Json<FilterIndex> {
    Json(filters.signed_filter_index())
}

#[cfg(test)]
mod tests;
