//! The maintainer area (D0086): a login with the maintainer secret, then a dashboard that
//! polls the node's services and a panel to manage the node's labels.

pub(crate) mod adopt;
pub(crate) mod auth;
pub(crate) mod dashboard;
pub(crate) mod labels;
pub(crate) mod outside;
pub(crate) mod seeds;

use axum::{
    Extension,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};

use crate::{csrf::Visitor, notice::notice, state::AppState};

pub use auth::read_secret;

/// `GET /maintainer`: the dashboard with a valid session, else the login form; 404 while no
/// maintainer secret is configured.
pub(crate) async fn page(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
) -> Response {
    let Some(maintainer) = &state.maintainer else {
        return not_found(&state).await;
    };
    no_store(if maintainer.logged_in(&headers) {
        dashboard::dashboard(&state, &visitor).await
    } else {
        auth::login_page(&state, &visitor, StatusCode::OK, None)
    })
}

/// The dashboard and the session's pages and redirects stay out of every cache: a shared or
/// back-button copy would show the dashboard after a logout.
pub(crate) fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) async fn not_found(state: &AppState) -> Response {
    notice(state, StatusCode::NOT_FOUND, "This page does not exist.").await
}
