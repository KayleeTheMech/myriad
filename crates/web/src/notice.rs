//! The notice page every refused or failed form answers with.

use askama::Template;
use axum::{http::StatusCode, response::Response};

use crate::{
    render::render,
    state::{AppState, Reply},
};

/// Longest engine message shown on a page.
const MESSAGE_CHARS: usize = 300;

#[derive(Template)]
#[template(path = "notice.html")]
struct NoticePage {
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
    message: String,
}

/// A notice over an empty search form with the node's switch defaults.
pub(crate) async fn notice(state: &AppState, status: StatusCode, message: &str) -> Response {
    let defaults = state.switch_defaults().await;
    render(
        status,
        &NoticePage {
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
            message: message.to_owned(),
        },
    )
}

/// A notice over a search form refilled with the visitor's query and switches, without asking
/// the engine, so a refused search costs it nothing. Unless both switches are known, the form
/// is sent without its "submitted" mark, so an unticked box means the node's default.
pub(crate) fn notice_for_search(
    status: StatusCode,
    message: &str,
    query: &str,
    local_only: Option<bool>,
    low_trust: Option<bool>,
) -> Response {
    render(
        status,
        &NoticePage {
            query: query.to_owned(),
            local_only: local_only.unwrap_or(false),
            low_trust: low_trust.unwrap_or(false),
            defaults_known: local_only.is_some() && low_trust.is_some(),
            message: message.to_owned(),
        },
    )
}

pub(crate) async fn forbidden(state: &AppState) -> Response {
    notice(
        state,
        StatusCode::FORBIDDEN,
        "This form is expired or did not come from this site. Reload the page and try again.",
    )
    .await
}

/// The engine could not be reached. The message names no URL, query or tag.
pub(crate) async fn unreachable(state: &AppState, err: &reqwest::Error) -> Response {
    tracing::warn!("engine request failed: {err}");
    notice(
        state,
        StatusCode::BAD_GATEWAY,
        "The search engine is unreachable. Please try again later.",
    )
    .await
}

pub(crate) async fn refused(state: &AppState, reply: &Reply) -> Response {
    let (status, message) = engine_message(reply);
    notice(state, status, &message).await
}

/// The engine's plain-text message for any non-2xx answer (it carries no query, URL or code); a
/// 4xx keeps its status, anything else shows as 502.
pub(crate) fn engine_message(reply: &Reply) -> (StatusCode, String) {
    let text: String = reply.body.trim().chars().take(MESSAGE_CHARS).collect();
    let status = if reply.status.is_client_error() {
        reply.status
    } else {
        StatusCode::BAD_GATEWAY
    };
    if text.is_empty() {
        (status, format!("The engine answered {}.", reply.status))
    } else {
        (status, text)
    }
}
