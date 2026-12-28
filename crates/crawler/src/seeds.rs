use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;

use common::crawl::VolunteeredSeed;
use serde::Deserialize;

use crate::crawl::{Crawler, VolunteerRefusal};

#[derive(Deserialize)]
pub(crate) struct Volunteered {
    url: String,
}

/// `GET /seeds`: the volunteered seeds with when each was added, newest first. Open like the
/// route above, so it carries only what `POST` took in.
pub(crate) async fn list_seeds(State(crawler): State<Arc<Crawler>>) -> Json<Vec<VolunteeredSeed>> {
    Json(crawler.volunteered())
}

#[derive(Deserialize)]
pub(crate) struct Removed {
    url: String,
    /// Also have the index delete every page of the seed's domain.
    #[serde(default)]
    delete_pages: bool,
}

/// `DELETE /seeds`: 204 when the seed is forgotten, 404 when it was not volunteered. Pages the
/// seed already brought in stay indexed, unless `delete_pages` is set: then the index deletes
/// every page of the seed's domain (400 before anything changes when it has none, 502 when the
/// index fails after the seed was forgotten). Only a volunteered seed names a domain to delete.
/// If it was the host's last volunteered seed, the running crawl drops the host's waiting links;
/// fetches already running finish.
pub(crate) async fn remove_seed(
    State(crawler): State<Arc<Crawler>>,
    Json(request): Json<Removed>,
) -> Result<StatusCode, (StatusCode, &'static str)> {
    let domain = if request.delete_pages {
        Some(
            Crawler::site_domain(&request.url)
                .ok_or((StatusCode::BAD_REQUEST, "the site has no domain to delete"))?,
        )
    } else {
        None
    };
    if !crawler.unvolunteer(&request.url) {
        return Err((StatusCode::NOT_FOUND, "not a volunteered seed"));
    }
    if let Some(domain) = domain
        && let Err(err) = crawler.delete_domain(&domain).await
    {
        tracing::warn!("index refused to delete a removed seed's pages: {err}");
        return Err((
            StatusCode::BAD_GATEWAY,
            "seed removed, the index did not delete its pages",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests;

/// A site volunteered as a seed of the public crawl: 202 when queued, 400 when the crawler
/// would not fetch it, 503 at the cap. The route has no login; compose publishes the port on
/// 127.0.0.1 only, and the web's proof-of-work and rate limits guard the form that calls it.
/// The URL is never logged.
pub(crate) async fn seeds(
    State(crawler): State<Arc<Crawler>>,
    Json(request): Json<Volunteered>,
) -> (StatusCode, String) {
    match crawler.volunteer_resolved(&request.url).await {
        Ok(()) => (StatusCode::ACCEPTED, String::new()),
        Err(VolunteerRefusal::Invalid(why)) => (StatusCode::BAD_REQUEST, why.to_owned()),
        Err(VolunteerRefusal::Full) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "the crawler takes no more seeds".to_owned(),
        ),
    }
}
