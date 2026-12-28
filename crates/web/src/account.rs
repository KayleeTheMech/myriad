//! The account page and the browser's calls to the engine's user routes (D0077, D0078).

use askama::Template;
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    csrf::{TOKEN_HEADER, Visitor},
    notice::{forbidden, unreachable},
    render::render,
    session,
    state::AppState,
};

#[derive(Template)]
#[template(path = "account/account.html")]
struct AccountPage {
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
    /// The node's key as issuer; part of the password salt in `static/js/tagger.js`.
    issuer_key: String,
    /// The operator's switch: whether the node offers to store encrypted keys.
    key_storage: bool,
    /// For the `X-CSRF-Token` header of `POST /account/...`.
    token: String,
}

/// The engine's `GET /users`.
#[derive(Deserialize)]
struct Users {
    issuer_key: String,
    key_storage: bool,
}

/// `GET /account` (D0077): login, registration and, behind "Keys and backups", the
/// browser's tagger key, all forms of `static/js/tagger.js`. They stay hidden without the
/// script, which then leaves every submission anonymous.
pub(crate) async fn account_page(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
) -> Response {
    let users: Users = match state.engine_get("users").await {
        Ok(users) => users,
        Err(err) => return unreachable(&state, &err).await,
    };
    let defaults = state.switch_defaults().await;
    render(
        StatusCode::OK,
        &AccountPage {
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
            issuer_key: users.issuer_key,
            key_storage: users.key_storage,
            token: state.csrf.token(&visitor, "account"),
        },
    )
}

/// `POST /account/{register|login|storage|recertify|password|logout}`, sent by
/// `static/js/tagger.js` only, with the token in the `X-CSRF-Token` header. Forwarded to the
/// engine's `POST /users/{action}`; its status and body come back as they are, a 5xx as 502.
/// Nothing of the body is logged: it holds the user name, the invite code and the login secret.
pub(crate) async fn account(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    Path(action): Path<String>,
    headers: HeaderMap,
    Json(sent): Json<Value>,
) -> Response {
    let token = headers
        .get(TOKEN_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if action == "logout" {
        return logout(&state, &visitor, &headers, &sent, token).await;
    }
    if !state.csrf.check(&visitor, "account", token) {
        return forbidden(&state).await;
    }
    let Some(fields) = account_fields(&action) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(sent) = sent.as_object() else {
        return (StatusCode::BAD_REQUEST, "expected a JSON object").into_response();
    };
    let body: serde_json::Map<String, Value> = fields
        .iter()
        .filter_map(|&field| Some((field.to_owned(), sent.get(field)?.clone())))
        .collect();
    let user = body
        .get("user")
        .and_then(Value::as_str)
        .map(|user| user.trim().to_owned());
    let reply = match state
        .engine_post(&format!("users/{action}"), &Value::Object(body))
        .await
    {
        Ok(reply) => reply,
        Err(err) => {
            tracing::warn!("engine request failed: {err}");
            return (
                StatusCode::BAD_GATEWAY,
                "The search engine is unreachable. Please try again later.",
            )
                .into_response();
        }
    };
    let (status, content_type) = if reply.status.is_success() {
        (reply.status, "application/json")
    } else if reply.status.is_client_error() {
        (reply.status, "text/plain; charset=utf-8")
    } else {
        (StatusCode::BAD_GATEWAY, "text/plain; charset=utf-8")
    };
    let mut response = (status, [(header::CONTENT_TYPE, content_type)], reply.body).into_response();
    // The engine checked the login secret (or the invite): from now on this browser is the
    // user to the engine, on every device it logs in from (D0078).
    // A password change ends the user's sessions on other devices; this browser's stays.
    if reply.status.is_success()
        && action == "password"
        && let Some(user) = user.as_deref().filter(|user| !user.is_empty())
    {
        state.sessions.end_others(user, &headers, true);
    }
    if reply.status.is_success()
        && ["login", "register"].contains(&action.as_str())
        && let Some(user) = user.filter(|user| !user.is_empty())
    {
        match state.sessions.start(&user) {
            Ok(cookie) => {
                response.headers_mut().append(header::SET_COOKIE, cookie);
            }
            Err(err) => tracing::error!("random session id: {err}"),
        }
    }
    response
}

/// The node's issuer key for the signing pages. A failure is the engine not answering, never
/// "no key": the pages then disable their submit buttons.
pub(crate) async fn issuer_key(state: &AppState) -> Option<String> {
    match state.engine_get::<Users>("users").await {
        Ok(users) => Some(users.issuer_key),
        Err(err) => {
            tracing::warn!("engine request failed: {err}");
            None
        }
    }
}

/// Ends the web session (D0078), with `{"everywhere": true}` every session of the user; the
/// script forgets the browser's key itself. A logout must work after the page's token has
/// expired (a kiosk left open), so a same-origin request needs no token: the session cookie
/// is `SameSite=Lax` and is not sent with another site's POST anyway, and a cross-site
/// request still needs the token.
async fn logout(
    state: &AppState,
    visitor: &Visitor,
    headers: &HeaderMap,
    sent: &Value,
    token: &str,
) -> Response {
    let same_origin = !common::local_host::is_cross_site(headers);
    if !same_origin && !state.csrf.check(visitor, "account", token) {
        return forbidden(state).await;
    }
    if sent.get("everywhere").and_then(Value::as_bool) == Some(true)
        && let Some(user) = session::current_user()
    {
        state.sessions.end_others(&user, headers, false);
    }
    let mut response = StatusCode::NO_CONTENT.into_response();
    response
        .headers_mut()
        .append(header::SET_COOKIE, state.sessions.end(headers));
    response
}

/// The fields of each engine `POST /users/{action}`; anything else the script sends is dropped.
fn account_fields(action: &str) -> Option<&'static [&'static str]> {
    match action {
        "register" => Some(&["user", "login", "code", "tagger_key", "stored_key"]),
        "login" => Some(&["user", "login"]),
        // `tagger_key` names the key a `stored_key` holds; the engine takes the copy only for its
        // active certificate's key.
        "storage" => Some(&["user", "login", "tagger_key", "stored_key"]),
        "recertify" => Some(&["user", "login", "tagger_key", "stored_key"]),
        "password" => Some(&["user", "login", "new_login", "tagger_key", "stored_key"]),
        _ => None,
    }
}
