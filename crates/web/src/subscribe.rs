//! Users' own subscriptions (D0059, D0078): `/subscribe` previews a filter from its locator and
//! lets a logged-in user subscribe; `/filters/unsubscribe` unsubscribes. The engine fetches and
//! checks the host's index and keeps the subscription with the user.
//!
//! A filter's locator is its URL at the host with the host key in the fragment,
//! `http://filters-1:29175/filters/cats#key=<key>`: one string to paste or print, and the fragment
//! never reaches a server when a browser opens it.

use askama::Template;
use axum::{
    Extension, Form,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    csrf::Visitor,
    filter_info::{badge_class, bounded, fingerprint, host_tone},
    notice::{forbidden, notice},
    render::render,
    session,
    state::{AppState, Reply, admitted},
};

const PURPOSE: &str = "subscribe";
/// The token of this node's own "Show the filter" and "Add a filter" forms. A preview makes the
/// engine fetch the host, so only a request carrying it fetches: a link from another site or
/// another node's "Subscribe from your node" shows the address first. Browsers send
/// no `Sec-Fetch-Site` to a plain-HTTP node on a LAN, so that header alone cannot tell.
const PREVIEW: &str = "subscribe-preview";

/// Longest filter address, key or locator taken from a request.
const MAX_LOCATOR_BYTES: usize = 2_048;

/// `url#key=<key>`.
pub(crate) fn locator(url: &str, key: &str) -> String {
    format!("{url}#key={key}")
}

/// The URL and key of a locator; `None` for text that is no URL or carries no `#key=`.
fn parse_locator(text: &str) -> Option<(String, String)> {
    let mut url = reqwest::Url::parse(text.trim()).ok()?;
    let key = url.fragment()?.strip_prefix("key=")?.to_owned();
    if key.is_empty() {
        return None;
    }
    url.set_fragment(None);
    Some((url.to_string(), key))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SubscribeParams {
    /// A locator.
    locator: String,
    /// The filter's URL (or a locator), with `key` apart.
    filter: String,
    key: String,
    /// The [`PREVIEW`] token of this node's own form (the POST body only).
    csrf: String,
}

impl SubscribeParams {
    /// The filter's URL and key, from either form of the request.
    fn target(&self) -> Option<(String, String)> {
        // The page echoes these and the engine call carries them in its URL, so a form of
        // megabytes is no filter locator.
        if self.filter.len().max(self.locator.len()) > MAX_LOCATOR_BYTES
            || self.key.len() > MAX_LOCATOR_BYTES
        {
            return None;
        }
        let (filter, key) = (self.filter.trim(), self.key.trim());
        if !filter.is_empty() && !key.is_empty() {
            return Some((filter.to_owned(), key.to_owned()));
        }
        parse_locator(filter).or_else(|| parse_locator(&self.locator))
    }
}

/// The engine's `GET /users/subscriptions/preview`.
#[derive(Deserialize)]
struct EnginePreview {
    #[serde(default)]
    filter: Option<common::FilterInfo>,
    fingerprint: String,
    subscribable: bool,
    #[serde(default)]
    reason: Option<String>,
    /// For a logged-in user and a host outside the trusted network: their count and the cap.
    #[serde(default)]
    outside: Option<crate::filter_info::Outside>,
}

struct Preview {
    /// Absent when the host serves no filter index.
    name: Option<String>,
    title: Option<String>,
    description: Option<String>,
    criteria: Option<String>,
    usage: &'static str,
    tone_class: &'static str,
    /// The colour's name as shown: one of `common::TONES`, else "grey"; `None` without one.
    tone: Option<&'static str>,
    fingerprint: String,
    subscribable: bool,
    reason: Option<String>,
    /// The filter's host is outside the node's trusted network: the user's count and the cap.
    outside: Option<(usize, usize)>,
}

impl From<EnginePreview> for Preview {
    fn from(preview: EnginePreview) -> Self {
        let text = |text: &Option<String>, max| {
            text.as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| bounded(text, max))
        };
        let filter = preview.filter.as_ref();
        Preview {
            name: filter.map(|filter| bounded(&filter.name, common::FILTER_TITLE_CHARS)),
            title: filter.and_then(|filter| text(&filter.title, common::FILTER_TITLE_CHARS)),
            description: filter
                .and_then(|filter| text(&filter.description, common::FILTER_TEXT_CHARS)),
            criteria: filter.and_then(|filter| text(&filter.criteria, common::FILTER_TEXT_CHARS)),
            usage: match filter.map(|filter| filter.tier) {
                Some(common::Tier::Label) => "labels results; each search may favor or disfavor it",
                Some(common::Tier::Block) => "blocks pages",
                None => "unknown",
            },
            tone_class: badge_class(host_tone(filter.and_then(|filter| filter.tone.as_deref()))),
            tone: filter
                .and_then(|filter| filter.tone.as_deref())
                .map(|tone| {
                    common::TONES
                        .iter()
                        .copied()
                        .find(|known| *known == tone)
                        .unwrap_or("grey")
                }),
            fingerprint: bounded(&preview.fingerprint, 64),
            subscribable: preview.subscribable,
            reason: preview.reason.map(|reason| bounded(&reason, 300)),
            outside: preview.outside.map(|o| (o.used, o.cap)),
        }
    }
}

#[derive(Template)]
#[template(path = "filters/subscribe.html")]
struct SubscribePage {
    /// Opened from another site's link (as far as the browser says): the overlay says so.
    from_elsewhere: bool,
    /// A filter arrived without this node's form token: the overlay shows its address and waits
    /// for "Show the filter".
    waiting: bool,
    query: String,
    local_only: bool,
    low_trust: bool,
    defaults_known: bool,
    /// What the form shows again.
    filter: String,
    key: String,
    /// The filter's host as its URL names it, for the overlay.
    host: String,
    /// The first 16 characters of `key` in groups, computed here before any fetch.
    key_fingerprint: String,
    preview: Option<Preview>,
    /// The engine refused the preview (a bad URL or key) or did not answer.
    error: Option<String>,
    logged_in: bool,
    token: String,
    /// For this node's "Show the filter" and "Add a filter" forms.
    preview_token: String,
}

impl SubscribePage {
    /// The overlay over the page: a filter arrived, waiting or shown, and nothing went wrong.
    fn overlay(&self) -> bool {
        self.waiting || self.preview.is_some()
    }
}

/// `GET /subscribe`: the "Add a filter" form; with a locator (or URL and key) an overlay over it,
/// first with the filter's address and "Show the filter", then, once asked from this node's own
/// form, the host's whole description of the filter with Accept and Decline.
pub async fn page(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Query(params): Query<SubscribeParams>,
) -> Response {
    // A GET never fetches: whatever it carries, it is a link anyone could have made.
    show_filter(&state, &visitor, &headers, params, false).await
}

/// `POST /subscribe/show`: "Show the filter" and "Add a filter". The token travels in the body, so
/// it never reaches the address bar, history or a Referer. A POST without this node's token
/// (a form on another site) gets the waiting overlay and no fetch, as a link does.
pub async fn show(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(params): Form<SubscribeParams>,
) -> Response {
    let asked = state.csrf.check(&visitor, PREVIEW, &params.csrf);
    show_filter(&state, &visitor, &headers, params, asked).await
}

/// The page for `params`; `asked` is true only for a request that proved it came from this
/// node's own form.
async fn show_filter(
    state: &AppState,
    visitor: &Visitor,
    headers: &HeaderMap,
    params: SubscribeParams,
    asked: bool,
) -> Response {
    let user = session::current_user();
    let target = params.target();
    let (mut preview, mut error, mut status) = (None, None, StatusCode::OK);
    // A preview makes the engine fetch the host: only when asked from this node's own form,
    // never on another site's link or image (a port scan from the node's networks), and
    // limited per client (security review 2, L1).
    let waiting = target.is_some() && !asked;
    let from_elsewhere = waiting && common::local_host::is_cross_site(headers);
    if waiting {
        // The overlay asks again from this site.
    } else if target.is_some() && !admitted(&state.previews) {
        status = StatusCode::TOO_MANY_REQUESTS;
        error = Some(
            "Too many filter previews from this address in the last minute. Wait a moment and try again."
                .to_owned(),
        );
    } else if let Some((url, key)) = &target {
        let mut path = reqwest::Url::parse("http://web.invalid/users/subscriptions/preview")
            .expect("fixed URL");
        path.query_pairs_mut()
            .append_pair("url", url)
            .append_pair("key", key);
        if let Some(user) = &user {
            path.query_pairs_mut().append_pair("user", user);
        }
        let path = format!(
            "users/subscriptions/preview?{}",
            path.query().unwrap_or_default()
        );
        match state.engine_get_reply(&path).await {
            Ok(reply) if reply.status.is_success() => {
                match serde_json::from_str::<EnginePreview>(&reply.body) {
                    Ok(answer) => preview = Some(Preview::from(answer)),
                    Err(_) => error = Some("The engine's answer was not understood.".to_owned()),
                }
            }
            Ok(reply) => error = Some(reason(&reply)),
            Err(err) => {
                tracing::warn!("engine request failed: {err}");
                error =
                    Some("The search engine is unreachable. Please try again later.".to_owned());
            }
        }
    } else if !params.filter.trim().is_empty() || !params.locator.trim().is_empty() {
        error = Some(
            "That is no filter locator: paste the filter's URL ending in #key=…, or give the URL and the key."
                .to_owned(),
        );
    }
    if error.is_some() && status == StatusCode::OK {
        status = StatusCode::BAD_REQUEST;
    }
    let defaults = state.switch_defaults().await;
    let (filter, key) = target.unwrap_or_default();
    let host = reqwest::Url::parse(&filter)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?.to_owned();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .unwrap_or_default();
    render(
        status,
        &SubscribePage {
            from_elsewhere,
            waiting,
            query: String::new(),
            local_only: defaults.is_some_and(|d| d.local_only),
            low_trust: defaults.is_some_and(|d| d.low_trust),
            defaults_known: defaults.is_some(),
            key_fingerprint: fingerprint(&key),
            host: bounded(&host, 200),
            filter,
            key,
            preview,
            error,
            logged_in: user.is_some(),
            token: state.csrf.token(visitor, PURPOSE),
            preview_token: state.csrf.token(visitor, PREVIEW),
        },
    )
}

/// The engine's plain-text reason, bounded; its status when it gave none.
fn reason(reply: &Reply) -> String {
    let text: String = reply.body.trim().chars().take(300).collect();
    if text.is_empty() {
        format!("The engine answered {}.", reply.status)
    } else {
        text
    }
}

/// Sends a subscription change for the session's user; back to `/filters` when done.
async fn change(state: &AppState, path: &str, body: serde_json::Value) -> Response {
    // Each change makes the engine fetch and rewrite; the tag actions' per-client budget.
    if !admitted(&state.writes) {
        return notice(
            state,
            StatusCode::TOO_MANY_REQUESTS,
            "Too many changes from this address in the last minute. Wait a moment and try again.",
        )
        .await;
    }
    match state.engine_post(path, &body).await {
        Ok(reply) if reply.status.is_success() => Redirect::to("/filters").into_response(),
        Ok(reply) => {
            let status = if reply.status.is_client_error() {
                reply.status
            } else {
                StatusCode::BAD_GATEWAY
            };
            notice(state, status, &reason(&reply)).await
        }
        Err(err) => {
            tracing::warn!("engine request failed: {err}");
            notice(
                state,
                StatusCode::BAD_GATEWAY,
                "The search engine is unreachable. Please try again later.",
            )
            .await
        }
    }
}

/// The session's user, or the answer for a request without one.
async fn user_or_refusal(
    state: &AppState,
    visitor: &Visitor,
    token: &str,
) -> Result<String, Box<Response>> {
    if !state.csrf.check(visitor, PURPOSE, token) {
        return Err(Box::new(forbidden(state).await));
    }
    match session::current_user() {
        Some(user) => Ok(user),
        None => Err(Box::new(
            notice(
                state,
                StatusCode::FORBIDDEN,
                "Log in on the account page to subscribe to filters.",
            )
            .await,
        )),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct ConfirmForm {
    csrf: String,
    url: String,
    key: String,
}

/// `POST /subscribe`: the confirm, `POST /users/subscriptions` for the session's user.
pub async fn confirm(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    Form(form): Form<ConfirmForm>,
) -> Response {
    let user = match user_or_refusal(&state, &visitor, &form.csrf).await {
        Ok(user) => user,
        Err(response) => return *response,
    };
    let body = json!({ "user": user, "url": form.url, "key": form.key });
    change(&state, "users/subscriptions", body).await
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct UnsubscribeForm {
    csrf: String,
    url: String,
}

/// `POST /filters/unsubscribe`: `POST /users/subscriptions/remove` for the session's user.
pub async fn unsubscribe(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    Form(form): Form<UnsubscribeForm>,
) -> Response {
    let user = match user_or_refusal(&state, &visitor, &form.csrf).await {
        Ok(user) => user,
        Err(response) => return *response,
    };
    change(
        &state,
        "users/subscriptions/remove",
        json!({ "user": user, "url": form.url }),
    )
    .await
}

/// One of the session user's subscriptions, from `GET /users/subscriptions`.
#[derive(Deserialize)]
pub(crate) struct Subscription {
    /// The filter's name on this node.
    pub(crate) filter: String,
    pub(crate) url: String,
}

/// The session user's subscriptions; empty without a session or an answer.
pub(crate) async fn subscriptions(state: &AppState) -> Vec<Subscription> {
    let Some(user) = session::current_user() else {
        return Vec::new();
    };
    let mut url = reqwest::Url::parse("http://web.invalid/users/subscriptions").expect("fixed URL");
    url.query_pairs_mut().append_pair("user", &user);
    let path = format!("users/subscriptions?{}", url.query().unwrap_or_default());
    state.engine_get(&path).await.unwrap_or_else(|err| {
        tracing::debug!("engine subscriptions unavailable: {err}");
        Vec::new()
    })
}

/// The token of the subscribe and unsubscribe forms on `/filters`.
pub(crate) fn token(state: &AppState, visitor: &Visitor) -> String {
    state.csrf.token(visitor, PURPOSE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locator_is_the_url_with_the_key_in_its_fragment() {
        let url = "http://filters-1:29175/filters/cats";
        let text = locator(url, "KEY-1_x");
        assert_eq!(text, "http://filters-1:29175/filters/cats#key=KEY-1_x");
        assert_eq!(
            parse_locator(&format!(" {text} ")),
            Some((url.to_owned(), "KEY-1_x".to_owned()))
        );
        for bad in [
            "",
            "cats#key=K",
            "http://h/filters/c",
            "http://h/filters/c#key=",
            "http://h/filters/c#k=K",
        ] {
            assert_eq!(parse_locator(bad), None, "{bad:?}");
        }
        let both = SubscribeParams {
            filter: url.to_owned(),
            key: "K".to_owned(),
            ..Default::default()
        };
        assert_eq!(both.target(), Some((url.to_owned(), "K".to_owned())));
        let pasted = SubscribeParams {
            filter: text.clone(),
            ..Default::default()
        };
        assert_eq!(
            pasted.target(),
            Some((url.to_owned(), "KEY-1_x".to_owned()))
        );
    }

    #[test]
    fn an_oversized_filter_key_or_locator_is_no_target() {
        let long = "k".repeat(MAX_LOCATOR_BYTES + 1);
        for params in [
            SubscribeParams {
                filter: format!("http://h/filters/c#key={long}"),
                ..Default::default()
            },
            SubscribeParams {
                locator: format!("http://h/filters/c#key={long}"),
                ..Default::default()
            },
            SubscribeParams {
                filter: "http://h/filters/c".to_owned(),
                key: long,
                ..Default::default()
            },
        ] {
            assert_eq!(params.target(), None);
        }
    }
}
