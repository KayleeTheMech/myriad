use std::collections::HashMap;
use std::sync::Arc;

use crate::crawl::{Config, Crawler};
use crate::routes::router;
use crate::settings;

/// Serves `crawler`'s routes on a free local port; returns the base URL.
pub(crate) async fn spawn(crawler: Arc<Crawler>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router(crawler)).await.unwrap() });
    format!("http://{addr}")
}

pub(crate) fn crawler() -> Arc<Crawler> {
    Arc::new(Crawler::new("http://127.0.0.1:9", Config::default()))
}

/// The settings `vars` give, as `settings::config` reads them.
pub(crate) fn config_from(vars: &[(&str, &str)]) -> Result<Config, String> {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    settings::config(|name| vars.get(name).cloned())
}
