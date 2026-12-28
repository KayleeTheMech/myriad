//! The MyriadNode web UI: the search pages, the tagging forms, the account and filters pages,
//! the peers, display and maintainer pages, and the static files they load.

mod account;
mod assets;
mod client;
mod config;
mod csrf;
mod display;
mod filter_info;
mod filters;
mod footer;
mod format;
mod images;
mod maintainer;
mod notice;
mod peers;
mod poll;
mod render;
mod roles;
mod routes;
mod search;
mod session;
mod state;
mod stats;
mod submit;
mod subscribe;
mod tagging;

use std::sync::Arc;

use axum::{Router, middleware};

pub use config::Config;
pub use maintainer::read_secret;
pub use state::MAX_FORM_BYTES;

/// The web for `config`. `maintainer_secret`: the content of `config.maintainer_token_file`
/// (`keys/maintainer.token`), read by the caller; `None` leaves the dashboard off.
pub fn app(
    config: &Config,
    maintainer_secret: Option<&str>,
) -> Result<Router, Box<dyn std::error::Error>> {
    let state = state::AppState::new(config, maintainer_secret)?;
    let csrf = state.csrf.clone();
    let sessions = state.sessions.clone();
    let footer = state.footer.clone();
    let router = routes::router(state);
    // Bodies are read after the Host guard; the visitor cookie is set even on a 413.
    Ok(common::limits::limit_body(router, MAX_FORM_BYTES)
        .layer(middleware::from_fn_with_state(footer, footer::footer_scope))
        .layer(middleware::from_fn_with_state(
            Arc::new(config.trusted_proxies.clone()),
            client::client_scope,
        ))
        .layer(middleware::from_fn_with_state(
            sessions,
            session::middleware,
        ))
        .layer(middleware::from_fn_with_state(csrf, csrf::visitor))
        // DNS-rebinding guard, as on the engine's user API (`web-1` passes), plus the names of
        // `MYRIAD_WEB_HOSTS`.
        .layer(middleware::from_fn_with_state(
            Arc::<[String]>::from(config.web_hosts.clone()),
            common::local_host::middleware_allowing,
        ))
        // Outermost, so the guards' own refusals carry it too.
        .layer(middleware::map_response(assets::content_security_policy)))
}

/// Serves `app` on `listener` until shutdown: at most `config.connections_per_address` open
/// connections per client address, trusted proxies exempt, so one address cannot hold every slot
/// when the web is published directly on a LAN.
pub fn serve(
    app: Router,
    config: &Config,
    listener: tokio::net::TcpListener,
) -> impl Future<Output = std::io::Result<()>> + use<> {
    common::serve_behind_proxy(
        app,
        listener,
        config.connections_per_address,
        config.trusted_proxies.clone(),
        config.client_policy.clone(),
    )
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;

    use super::*;

    // Multi-threaded: the blocking reads below must not stop the listener's task.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_listener_answers_503_over_the_address_cap() {
        let config = Config {
            connections_per_address: 3,
            ..Config::new("http://127.0.0.1:1", "http://127.0.0.1:1")
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve(app(&config, None).unwrap(), &config, listener));
        let request = b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";
        let held: Vec<TcpStream> = (0..3)
            .map(|_| {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream.write_all(b"GET /health HTTP/1.1\r\n").unwrap();
                stream
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut extra = TcpStream::connect(addr).unwrap();
        extra
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let _ = extra.write_all(request);
        let mut answer = Vec::new();
        let _ = extra.read_to_end(&mut answer);
        assert!(answer.starts_with(b"HTTP/1.1 503"), "{answer:?}");
        // A freed slot is taken again.
        drop(held);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut again = TcpStream::connect(addr).unwrap();
        again
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        again.write_all(request).unwrap();
        let mut answer = Vec::new();
        let _ = again.read_to_end(&mut answer);
        assert!(!answer.is_empty(), "no answer on a freed slot");
    }

    #[test]
    fn a_service_url_that_cannot_be_a_base_fails_startup() {
        for (engine, crawler, name) in [
            ("engine-1:29173", "http://127.0.0.1:1", "MYRIAD_ENGINE_URL"),
            (
                "http://127.0.0.1:1",
                "localhost:29172",
                "MYRIAD_CRAWLER_URL",
            ),
        ] {
            let err = app(&Config::new(engine, crawler), None).err().unwrap();
            assert!(err.to_string().starts_with(name), "{err}");
        }
        let filters = Config {
            filters_maintainer_url: Some("filters-1:29176".to_owned()),
            ..Config::new("http://e:1", "http://c:1")
        };
        let err = app(&filters, None).err().unwrap();
        assert!(
            err.to_string().starts_with("MYRIAD_FILTERS_MAINTAINER_URL"),
            "{err}"
        );
        let full = Config {
            filters_maintainer_url: Some("http://filters-1:29176".to_owned()),
            web_hosts: vec!["node.congress.example".to_owned()],
            ..Config::new("http://engine-1:29173", "http://crawler-1:29172")
        };
        assert!(app(&full, None).is_ok());
    }
}
