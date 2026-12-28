//! The HTTP client of calls that stay on the node's own network.

use std::time::Duration;

/// A client for the node's own services and its own filters host: no proxy, no redirects (a
/// redirect could point a call at an address it was not given, D0002), and `timeout` for a whole
/// request.
pub fn internal(timeout: Duration) -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .expect("a client without custom TLS builds")
}
