//! `POST /classifier/{filter}` on the maintainer port: the node's crawler adds a page its
//! classifier labelled to a label filter named in `MYRIAD_CLASSIFIER_FILTERS`, without a vote.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, Request, State},
    http::{StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};

use common::Tier;

use crate::maintainer::{NO_SUCH_FILTER, bears};
use crate::state::Filters;
use crate::tags::valid_id;

/// Largest body: one page id.
pub const MAX_BODY_BYTES: usize = 8 * 1024;
/// Entries the classifier may add to one filter, so a release stays within the label tier.
const MAX_CLASSIFIED: usize = 100_000;

#[derive(serde::Deserialize)]
pub struct Classified {
    id: String,
}

/// Refuses every request without the classifier's token, before its body is read. The
/// maintainer token is refused too, and without `MYRIAD_CLASSIFIER_FILTERS` there is no token.
pub async fn authorize(
    State(filters): State<Arc<Filters>>,
    request: Request,
    next: Next,
) -> Response {
    let allowed = filters
        .classifier_token
        .is_some_and(|token| bears(request.headers(), &token));
    if !allowed {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "the classifier token is missing or wrong",
        )
            .into_response();
    }
    next.run(request).await
}

/// Adds the page to the filter; it goes out with the next release. The store writer saves it
/// within a second.
pub async fn add(
    State(filters): State<Arc<Filters>>,
    Path(name): Path<String>,
    Json(body): Json<Classified>,
) -> Response {
    if !filters.config.classifier_filters.contains(&name) {
        return (StatusCode::FORBIDDEN, "not in MYRIAD_CLASSIFIER_FILTERS").into_response();
    }
    let id = body.id;
    if !valid_id(&id) || !id.starts_with("page:") || common::is_unlabelable(&id) {
        return (StatusCode::BAD_REQUEST, "not a labelable page id").into_response();
    }
    let mut state = filters.state.lock().unwrap();
    let Some(filter) = state
        .iter_mut()
        .find(|filter| filter.name == name && !filter.listing.retired)
    else {
        return NO_SUCH_FILTER.into_response();
    };
    // A block filter keeps pages out of indexes, which takes people's votes.
    if filter.tier != Tier::Label {
        return (StatusCode::FORBIDDEN, "not a label filter").into_response();
    }
    if !filter.classified.contains(&id) {
        if filter.classified.len() >= MAX_CLASSIFIED {
            return (StatusCode::CONFLICT, "the classifier's entries are full").into_response();
        }
        filter.classified.insert(id);
        filter.dirty = true;
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use reqwest::StatusCode;

    use crate::rules;
    use crate::testutil::Service;

    async fn post(service: &Service, token: &str, filter: &str, id: &str) -> StatusCode {
        let url = format!("{}/classifier/{filter}", service.maintainer);
        let request = service.http.post(url).bearer_auth(token);
        let sent = request.json(&serde_json::json!({ "id": id })).send().await;
        sent.unwrap().status()
    }

    fn token(service: &Service) -> String {
        let path = service.dir.path().join("classifier.token");
        std::fs::read_to_string(path).unwrap().trim().to_owned()
    }

    #[tokio::test]
    async fn the_classifier_token_adds_pages_to_the_named_label_filters_only() {
        let service = Service::start(&[("MYRIAD_CLASSIFIER_FILTERS", "useful,slop")]).await;
        let own = token(&service);
        let id = "page:example.org/a";
        for wrong in [service.token.as_str(), "", "x"] {
            assert_eq!(
                post(&service, wrong, "useful", id).await,
                StatusCode::UNAUTHORIZED
            );
        }
        assert_eq!(
            post(&service, &own, "useful", id).await,
            StatusCode::NO_CONTENT
        );
        // A block filter, a filter not named, and ids that are no page.
        for (filter, id, status) in [
            ("slop", id, StatusCode::FORBIDDEN),
            ("transphobic", id, StatusCode::FORBIDDEN),
            ("useful", "domain:example.org", StatusCode::BAD_REQUEST),
        ] {
            assert_eq!(post(&service, &own, filter, id).await, status, "{filter}");
        }
        let state = service.filters.state.lock().unwrap();
        let entries = rules::entries(&state, "useful", &Default::default()).unwrap();
        assert_eq!(entries.get(id), Some(&"classifier"));
        assert_eq!(entries.len(), 1);
    }

    #[tokio::test]
    async fn without_named_filters_there_is_no_token_and_the_route_refuses() {
        let service = Service::start(&[]).await;
        assert!(!service.dir.path().join("classifier.token").exists());
        assert_eq!(
            post(&service, &service.token, "useful", "page:example.org/a").await,
            StatusCode::UNAUTHORIZED
        );
    }

    #[tokio::test]
    async fn classified_pages_survive_a_restart() {
        let vars = [("MYRIAD_CLASSIFIER_FILTERS", "useful")];
        let service = Service::start(&vars).await;
        let id = "page:example.org/a";
        post(&service, &token(&service), "useful", id).await;
        service.filters.persist().unwrap();
        let again = service.restart(&vars).await;
        let state = again.filters.state.lock().unwrap();
        let entries = rules::entries(&state, "useful", &Default::default()).unwrap();
        assert!(entries.contains_key(id));
    }
}
