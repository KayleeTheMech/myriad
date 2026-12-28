//! The dashboard's "Outside filters" panel: each user who holds a filter from outside the
//! trusted network, with a button to bar them from the feature or lift the bar. A bar is the
//! node's brake on the feature, so the forms are plain POSTs with a CSRF token; the engine's
//! `POST /users/outside/bar` keeps it.

use axum::{
    Extension, Form,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::json;

use super::{no_store, not_found};
use crate::{
    csrf::Visitor,
    notice::{forbidden, notice},
    poll::poll,
    state::AppState,
};

const PURPOSE: &str = "maintainer-outside";

/// Rows shown; a node's users who use the feature are few.
const ROWS: usize = 200;

/// One user from the engine's `GET /users/outside`.
#[derive(Deserialize)]
pub(super) struct OutsideRow {
    pub(super) user: String,
    /// Their filters from outside the trusted network.
    pub(super) filters: usize,
    pub(super) barred: bool,
}

pub(super) struct OutsidePanel {
    pub(super) rows: Vec<OutsideRow>,
    pub(super) token: String,
}

/// The engine's `GET /users/outside` as a panel; `None` when it did not answer.
pub(super) async fn panel(state: &AppState, visitor: &Visitor) -> Option<OutsidePanel> {
    let rows: Vec<OutsideRow> = poll(
        state,
        state.engine_url("users/outside"),
        "engine outside filters",
    )
    .await?;
    Some(OutsidePanel {
        rows: rows.into_iter().take(ROWS).collect(),
        token: state.csrf.token(visitor, PURPOSE),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Bar {
    csrf: String,
    user: String,
    /// "yes" bars the user; anything else lifts the bar.
    barred: String,
}

/// `POST /maintainer/outside/bar`: `POST /users/outside/bar` on the engine.
pub async fn bar(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<Bar>,
) -> Response {
    let Some(maintainer) = &state.maintainer else {
        return not_found(&state).await;
    };
    if !maintainer.logged_in(&headers) {
        return no_store(Redirect::to("/maintainer").into_response());
    }
    if !state.csrf.check(&visitor, PURPOSE, &form.csrf) {
        return forbidden(&state).await;
    }
    let body = json!({ "user": form.user, "barred": form.barred == "yes" });
    match state.engine_post("users/outside/bar", &body).await {
        Ok(reply) if reply.status.is_success() => {
            no_store(Redirect::to("/maintainer").into_response())
        }
        Ok(reply) => {
            tracing::warn!(status = %reply.status, "engine refused an outside-filters bar");
            no_store(
                notice(
                    &state,
                    StatusCode::BAD_GATEWAY,
                    "The engine refused the change: the user may be gone.",
                )
                .await,
            )
        }
        Err(err) => {
            tracing::warn!("engine request failed: {err}");
            no_store(
                notice(
                    &state,
                    StatusCode::BAD_GATEWAY,
                    "The engine did not answer. Please try again later.",
                )
                .await,
            )
        }
    }
}
