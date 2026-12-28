//! `POST /allowlist`.

use std::sync::Arc;

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;

use common::page_id;

use super::bad_request;
use super::store::{MAX_ID_BYTES, changed};
use crate::state::Engine;

#[derive(Deserialize)]
pub struct AllowRequest {
    url: String,
}

/// `POST /allowlist`: shows a page a block filter holds, without the badge.
pub async fn allowlist(
    State(engine): State<Arc<Engine>>,
    Json(request): Json<AllowRequest>,
) -> Response {
    let Ok(id) = page_id(&request.url) else {
        return bad_request("not a page URL");
    };
    if id.len() > MAX_ID_BYTES {
        return bad_request("page id: at most 2048 bytes");
    }
    {
        let mut local = engine.local.lock().unwrap();
        // Nobody owns an entry, so at the cap the oldest one goes, not the new page.
        if local.allowlist.insert(id.clone()) {
            local.allowlist_order.push_back(id);
        }
        while local.allowlist.len() > engine.config.max_allowlist {
            let oldest = local.allowlist_order.pop_front();
            match oldest.or_else(|| local.allowlist.first().cloned()) {
                Some(oldest) => local.allowlist.remove(&oldest),
                None => break,
            };
        }
    }
    changed(&engine);
    StatusCode::NO_CONTENT.into_response()
}
