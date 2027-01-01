//! Startup helpers every service shares: tracing, serving until shutdown.

use axum::Router;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

use crate::{limits, panics};

/// Logs to stderr; level from `RUST_LOG`, `info` if unset. Panics are logged with their location
/// only, since a panic message can quote a URL or a query.
pub fn init_tracing() {
    let asked = std::env::var("RUST_LOG").unwrap_or_default();
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into());
    tracing_subscriber::fmt()
        .with_env_filter(without_client_addresses(quiet_pdf_parser(filter, &asked)))
        .init();
    panics::install_hook();
}

/// Serves `router` on `addr` until ctrl-c or SIGTERM, so containers stop without the kill timeout.
/// Handlers can extract `ConnectInfo<SocketAddr>` for the peer address. Within the listener
/// limits of [`limits`]: at most 512 open connections, request heads within 10 s, idle
/// keep-alive connections closed after 150 s.
pub async fn serve(router: Router, addr: &str) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr).await?;
    serve_with_address_cap(router, listener, limits::MAX_CONNECTIONS, Vec::new()).await
}

/// [`serve`] for a listener open to anyone: at most `per_address` open connections from one
/// address (IPv6 by /64); further ones get a 503 with `Retry-After` and are closed, so one client
/// cannot take every slot.
/// `trusted_proxies` are exempt, since every client behind a proxy shares its address. Takes a
/// bound listener, so tests can serve on port 0 and read the port.
pub async fn serve_with_address_cap(
    router: Router,
    listener: TcpListener,
    per_address: usize,
    trusted_proxies: Vec<limits::Network>,
) -> std::io::Result<()> {
    serve_behind_proxy(router, listener, per_address, trusted_proxies, None).await
}

/// [`serve_with_address_cap`] for a listener that is only meant to be reached through a proxy:
/// with a `policy` (`MYRIAD_REQUIRE_PROXY`) a request without a real client address is refused
/// with a 503, `/health` excepted.
pub async fn serve_behind_proxy(
    router: Router,
    listener: TcpListener,
    per_address: usize,
    trusted_proxies: Vec<limits::Network>,
    policy: Option<limits::ClientPolicy>,
) -> std::io::Result<()> {
    let local = listener.local_addr()?;
    if let Some(policy) = &policy {
        policy
            .check_own_address(local.ip())
            .map_err(std::io::Error::other)?;
    }
    tracing::info!("listening on {local}");
    let mut limits = limits::Limits::with_address_cap(per_address, trusted_proxies);
    limits.policy = policy;
    limits::run(listener, router, limits, shutdown_signal()).await
}

/// Waits for the first of a service's background tasks to end, which for loops that run for the
/// life of the process is a failure (a panic, or a return after a fatal error). The caller returns
/// the error from `main`, so the process exits non-zero and `restart:` policies bring it back.
/// Pends forever for an empty set. The log line carries no panic message, which can quote a URL
/// or a query; the panic hook logs where it was.
pub async fn first_to_end(mut tasks: tokio::task::JoinSet<()>) -> std::io::Error {
    let Some(ended) = tasks.join_next().await else {
        return std::future::pending().await;
    };
    let what = match ended {
        Ok(()) => "a background task returned",
        Err(err) if err.is_panic() => "a background task panicked",
        Err(_) => "a background task was cancelled",
    };
    tracing::error!("{what}, exiting");
    std::io::Error::other(what)
}

/// The PDF parser warns about every odd font, thousands of times per file, so only its errors are logged unless
/// `RUST_LOG` (`asked`) names it.
fn quiet_pdf_parser(filter: EnvFilter, asked: &str) -> EnvFilter {
    if asked.contains("pdf_extract") {
        return filter;
    }
    filter.add_directive("pdf_extract=error".parse().expect("valid directive"))
}

/// `axum::serve` logs every client's address at TRACE; addresses never reach logs (D0011),
/// whatever `RUST_LOG` asks for.
fn without_client_addresses(filter: EnvFilter) -> EnvFilter {
    filter.add_directive("axum::serve=off".parse().expect("valid directive"))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install ctrl-c handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
    tracing::info!("shutting down");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_task_that_returns_or_panics_ends_the_wait() {
        // A bounded wait, so a broken `first_to_end` fails instead of hanging the suite.
        let within =
            |tasks| tokio::time::timeout(std::time::Duration::from_secs(5), first_to_end(tasks));
        let mut returns = tokio::task::JoinSet::new();
        returns.spawn(async {});
        let ended = within(returns).await.expect("still waiting");
        assert_eq!(ended.to_string(), "a background task returned");
        let mut panics = tokio::task::JoinSet::new();
        panics.spawn(async { panic!("boom") });
        let ended = within(panics).await.expect("still waiting");
        assert_eq!(ended.to_string(), "a background task panicked");
    }

    #[tokio::test]
    async fn running_tasks_and_an_empty_set_keep_waiting() {
        let mut running = tokio::task::JoinSet::new();
        running.spawn(std::future::pending());
        for tasks in [running, tokio::task::JoinSet::new()] {
            let waited =
                tokio::time::timeout(std::time::Duration::from_millis(100), first_to_end(tasks));
            assert!(waited.await.is_err());
        }
    }

    #[test]
    fn client_addresses_are_filtered_even_at_trace() {
        let output = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let writer = output.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_env_filter(without_client_addresses(EnvFilter::new("trace")))
            .with_writer(move || SharedWriter(writer.clone()))
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            tracing::trace!(target: "axum::serve", "connection 192.0.2.7:4711 accepted");
            tracing::trace!(target: "engine", "kept");
        });
        let logged = String::from_utf8(output.lock().unwrap().clone()).unwrap();
        assert!(logged.contains("kept"), "{logged}");
        assert!(!logged.contains("192.0.2.7"), "{logged}");
    }

    struct SharedWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for SharedWriter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}
