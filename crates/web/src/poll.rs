//! Short GETs of the node's other services for the dashboard and the display page.

use std::time::Duration;

use serde::de::DeserializeOwned;

use common::limits::read_bounded;

use crate::{client::forward_client, state::AppState};

/// Per service polled; one that does not answer in time gets a notice, the page still renders.
const POLL_TIMEOUT: Duration = Duration::from_secs(3);

/// The most of one answer a poll reads, so a broken or hostile service cannot fill the web's
/// memory.
const POLL_BODY_LIMIT: u64 = 16 * 1024 * 1024;

/// GET with the short poll timeout; `None` when the service does not answer, or answers more
/// than [`POLL_BODY_LIMIT`].
pub(crate) async fn poll<T: DeserializeOwned>(
    state: &AppState,
    url: reqwest::Url,
    what: &str,
) -> Option<T> {
    // The crawler ignores the header; the engine reads it only from the web's address.
    poll_request(forward_client(state.http.get(url)), what).await
}

/// [`poll`] for a request built by the caller, such as one with a bearer token.
pub(crate) async fn poll_request<T: DeserializeOwned>(
    request: reqwest::RequestBuilder,
    what: &str,
) -> Option<T> {
    let result: Result<T, String> = async {
        let response = request
            .timeout(POLL_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|err| err.without_url().to_string())?;
        let body = read_bounded(response, POLL_BODY_LIMIT)
            .await
            .map_err(|err| err.to_string())?;
        serde_json::from_slice(&body).map_err(|err| err.to_string())
    }
    .await;
    result
        .inspect_err(|err| tracing::warn!("{what} unavailable: {err}"))
        .ok()
}
