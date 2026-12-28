use std::sync::Arc;

use axum::{
    Json, Router, middleware,
    response::Response,
    routing::{get, post},
};

use common::Health;

use crate::federation;
use crate::state::Node;

pub fn router(node: Arc<Node>) -> Router {
    common::limits::limit_body(
        Router::new()
            .route("/health", get(health))
            .route("/federation/search", post(federation::search))
            .route("/federation/info", post(federation::info))
            .with_state(node),
        federation::MAX_BODY_BYTES,
    )
    .layer(middleware::from_fn(federation_protocol))
}

async fn health() -> Json<Health> {
    Json(Health {
        service: env!("CARGO_PKG_NAME").to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        crawler: None,
    })
}

async fn federation_protocol(request: axum::extract::Request, next: middleware::Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        common::signing::PROTOCOL_HEADER,
        axum::http::HeaderValue::from(common::signing::PROTOCOL),
    );
    response
}
