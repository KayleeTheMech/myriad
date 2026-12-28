//! The dashboard's "Volunteered sites" panel: the seeds anyone submitted to the crawler, each
//! with a Remove button, and one that also deletes the site's pages after a confirmation page.
//! Removal is the operator's only brake on submissions, so the forms are plain POSTs with a CSRF
//! token; the crawler's `DELETE /seeds` does the work, the page deletion included.

use askama::Template;
use axum::{
    Extension, Form,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
};
use serde::Deserialize;
use serde_json::json;

use common::crawl::VolunteeredSeed;

use super::{no_store, not_found};
use crate::{
    csrf::Visitor,
    format::utc_text,
    notice::{forbidden, notice},
    poll::poll,
    render::render,
    state::AppState,
};

const PURPOSE: &str = "maintainer-seeds";

/// Rows shown; the cap on volunteered seeds is far larger than a projected screen reads.
const ROWS: usize = 200;

pub(super) struct SeedsPanel {
    pub(super) rows: Vec<SeedRow>,
    /// Every volunteered seed, shown or not.
    pub(super) total: usize,
    /// Seeds the public crawl has not taken up yet; `None` when `/status` did not answer.
    pub(super) queued: Option<u32>,
    pub(super) token: String,
}

pub(super) struct SeedRow {
    pub(super) url: String,
    /// "unknown" for a seed saved before the time was recorded.
    pub(super) added: String,
}

/// The crawler's `GET /seeds` as a panel; `None` when it did not answer.
pub(super) async fn panel(state: &AppState, visitor: &Visitor) -> Option<SeedsPanel> {
    let url = state
        .crawler
        .join("seeds")
        .expect("a fixed relative path joins a base URL, checked by `app`");
    let seeds: Vec<VolunteeredSeed> = poll(state, url, "crawler seeds").await?;
    Some(SeedsPanel {
        total: seeds.len(),
        rows: seeds
            .into_iter()
            .take(ROWS)
            .map(|seed| SeedRow {
                url: seed.url,
                added: seed.added.map_or_else(|| "unknown".to_owned(), utc_text),
            })
            .collect(),
        queued: None,
        token: state.csrf.token(visitor, PURPOSE),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Remove {
    csrf: String,
    url: String,
    /// "yes" asks to delete the site's pages too.
    delete_pages: String,
    /// "yes" once the confirmation page was answered.
    confirm: String,
}

/// Asks before the index loses a domain; shown on a page of its own so it works without script.
#[derive(Template)]
#[template(path = "maintainer/seed_remove.html")]
struct ConfirmPage {
    token: String,
    url: String,
    domain: String,
}

/// `POST /maintainer/seeds/remove`: `DELETE /seeds` on the crawler. A seed already gone counts
/// as removed. Pages the seed already brought in stay indexed, unless `delete_pages=yes` came
/// back with `confirm=yes`: without the confirmation the form only gets the question.
pub async fn remove(
    State(state): State<AppState>,
    Extension(visitor): Extension<Visitor>,
    headers: HeaderMap,
    Form(form): Form<Remove>,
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
    let delete_pages = form.delete_pages == "yes";
    if delete_pages && form.confirm != "yes" {
        let domain = reqwest::Url::parse(form.url.trim())
            .ok()
            .and_then(|url| url.host_str().and_then(|host| common::domain_id(host).ok()));
        let Some(domain) = domain else {
            return no_store(
                notice(
                    &state,
                    StatusCode::BAD_REQUEST,
                    "This site has no domain whose pages could be deleted.",
                )
                .await,
            );
        };
        return no_store(render(
            StatusCode::OK,
            &ConfirmPage {
                token: state.csrf.token(&visitor, PURPOSE),
                url: form.url,
                domain,
            },
        ));
    }
    let url = state
        .crawler
        .join("seeds")
        .expect("a fixed relative path joins a base URL, checked by `app`");
    let body = if delete_pages {
        json!({ "url": form.url, "delete_pages": true })
    } else {
        json!({ "url": form.url })
    };
    let sent = state.http.delete(url).json(&body).send().await;
    match sent {
        // Nothing was deleted: the seed is gone (an earlier click), so the pages are not asked for again.
        Ok(response) if delete_pages && response.status() == StatusCode::NOT_FOUND => no_store(
            notice(
                &state,
                StatusCode::NOT_FOUND,
                "This site is no longer volunteered, so no pages were deleted.",
            )
            .await,
        ),
        // The crawler forgot the seed before the index failed; the panel no longer lists it.
        Ok(response) if delete_pages && response.status() == StatusCode::BAD_GATEWAY => no_store(
            notice(
                &state,
                StatusCode::BAD_GATEWAY,
                "The site was removed, but the index did not delete its pages.",
            )
            .await,
        ),
        Ok(response)
            if response.status().is_success() || response.status() == StatusCode::NOT_FOUND =>
        {
            no_store(Redirect::to("/maintainer").into_response())
        }
        Ok(response) => {
            tracing::warn!(status = %response.status(), "crawler refused to remove a seed");
            no_store(
                notice(
                    &state,
                    StatusCode::BAD_GATEWAY,
                    "The crawler refused to remove the site.",
                )
                .await,
            )
        }
        Err(err) => {
            tracing::warn!("crawler request failed: {}", err.without_url());
            no_store(
                notice(
                    &state,
                    StatusCode::BAD_GATEWAY,
                    "The crawler did not answer. Please try again later.",
                )
                .await,
            )
        }
    }
}
