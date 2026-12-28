//! "Adopt" on the root's dashboard (D0061): the engine signs a new holder order for a block filter
//! whose holder is silent, with this node's filters service first.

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
    state::AppState,
};

pub(crate) const PURPOSE: &str = "maintainer-adopt";

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Adopt {
    csrf: String,
    filter: String,
}

/// `POST /maintainer/adopt`: the engine's `POST /community/adopt`; back to the dashboard on
/// success, else the engine's reason.
pub async fn adopt(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<Adopt>,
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
    let result = async {
        let response = state
            .http
            .post(state.engine_url("community/adopt"))
            .json(&json!({ "filter": form.filter }))
            .send()
            .await?;
        let status = response.status();
        Ok::<_, reqwest::Error>((status, response.text().await?))
    }
    .await;
    let (status, message) = match result {
        Ok((status, _)) if status.is_success() => {
            return no_store(Redirect::to("/maintainer").into_response());
        }
        Ok((status, text)) => {
            let reason: String = text.trim().chars().take(300).collect();
            let status = if status.is_client_error() {
                status
            } else {
                StatusCode::BAD_GATEWAY
            };
            (status, format!("The engine refused: {reason}"))
        }
        Err(_) => (
            StatusCode::BAD_GATEWAY,
            "The engine did not answer.".to_owned(),
        ),
    };
    no_store(notice(&state, status, &message).await)
}
