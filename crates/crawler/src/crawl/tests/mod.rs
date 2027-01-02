//! Crawl tests against real servers on 127.0.0.1:0; shared fixtures here, one module per area.

mod blocks;
mod bounds;
mod charset;
mod classify;
mod contained;
mod health;
mod hops;
mod host_seed;
mod limits;
mod never_panic;
mod order;
mod pdf;
mod politeness;
mod preferences;
mod redirects;
mod revisit;
mod scan;
mod scope;
mod share;
mod state;
mod status;
mod tls;
mod verify;
mod volunteer;

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use tokio::task::JoinSet;

use common::{IngestDocument, Language, ScopeStatus};

use super::*;
use crate::crawl::activity::InFlight;
use crate::crawl::fetch::{is_html, wants_page_body};
use crate::crawl::urls::{domain_key, stays_in_scope};
use crate::net::{Ranges, test_seam};

pub(super) type Posts = Arc<Mutex<Vec<(&'static str, IngestDocument)>>>;
/// Path and query of every request, with its arrival time.
pub(super) type Hits = Arc<Mutex<Vec<(String, Instant)>>>;

#[derive(Clone)]
pub(super) enum Reply {
    Html(String),
    /// A body of raw bytes with its `Content-Type`.
    Bytes(&'static str, Vec<u8>),
    Text(&'static str),
    Redirect(String),
    Status(u16),
}

/// Index stand-in on 127.0.0.1:0 recording which ingest route received each document.
pub(super) async fn spawn_index() -> (String, Posts) {
    let posts = Posts::default();
    let record = |route: &'static str| {
        move |State(posts): State<Posts>, axum::Json(doc): axum::Json<IngestDocument>| async move {
            posts.lock().unwrap().push((route, doc));
            StatusCode::NO_CONTENT
        }
    };
    let router = Router::new()
        .route("/documents", post(record("public")))
        .route("/private/documents", post(record("private")))
        .with_state(Arc::clone(&posts));
    (format!("http://{}", serve(router).await), posts)
}

/// A site on 127.0.0.1:0 answering by path and query, then by path (404 otherwise),
/// recording every request.
pub(super) async fn spawn_site(pages: Vec<(&'static str, Reply)>) -> (SocketAddr, Hits) {
    let hits = Hits::default();
    let pages: Arc<HashMap<&'static str, Reply>> = Arc::new(pages.into_iter().collect());
    let state = (Arc::clone(&hits), pages);
    let router =
        Router::new()
            .fallback(
                |State((hits, pages)): State<(Hits, Arc<HashMap<&'static str, Reply>>)>,
                 uri: Uri| async move {
                    let target = uri.path_and_query().map_or(uri.path(), |pq| pq.as_str());
                    hits.lock()
                        .unwrap()
                        .push((target.to_owned(), Instant::now()));
                    reply(pages.get(target).or_else(|| pages.get(uri.path())).cloned())
                },
            )
            .with_state(state);
    (serve(router).await, hits)
}

pub(super) fn reply(reply: Option<Reply>) -> Response {
    match reply {
        Some(Reply::Html(body)) => ([(header::CONTENT_TYPE, "text/html")], body).into_response(),
        Some(Reply::Bytes(content_type, body)) => {
            ([(header::CONTENT_TYPE, content_type)], body).into_response()
        }
        Some(Reply::Text(body)) => body.into_response(),
        Some(Reply::Redirect(to)) => (StatusCode::FOUND, [(header::LOCATION, to)]).into_response(),
        Some(Reply::Status(code)) => StatusCode::from_u16(code).unwrap().into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub(super) async fn serve(router: Router) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    addr
}

/// Fast limits for tests, with 8 workers in both scopes and no page or depth limit.
pub(super) fn test_config() -> Config {
    Config {
        bandwidth_kib_per_sec: NonZeroU32::new(100_000).unwrap(),
        host_interval: Duration::from_millis(1),
        max_pages_per_host: None,
        max_pages_per_domain: None,
        max_depth: None,
        public_workers: NonZeroUsize::new(8).unwrap(),
        private_workers: NonZeroUsize::new(8).unwrap(),
        ..Config::default()
    }
}

pub(super) fn crawler(index_url: &str) -> Arc<Crawler> {
    crawler_with(index_url, test_config())
}

pub(super) fn crawler_with(index_url: &str, config: Config) -> Arc<Crawler> {
    Arc::new(Crawler::new(index_url, config))
}

pub(super) fn paths(hits: &Hits) -> Vec<String> {
    let mut paths: Vec<String> = hits
        .lock()
        .unwrap()
        .iter()
        .map(|(p, _)| p.clone())
        .collect();
    paths.sort();
    paths
}

/// Route and URL path of every posted document.
pub(super) fn posted(posts: &Posts) -> Vec<(&'static str, String)> {
    let mut posted: Vec<_> = posted_urls(posts)
        .into_iter()
        .map(|(route, posted)| (route, url(&posted).path().to_owned()))
        .collect();
    posted.sort();
    posted
}

/// Route and full URL of every posted document.
pub(super) fn posted_urls(posts: &Posts) -> Vec<(&'static str, String)> {
    let mut posted: Vec<_> = posts
        .lock()
        .unwrap()
        .iter()
        .map(|(route, doc)| (*route, doc.url.clone()))
        .collect();
    posted.sort();
    posted
}

pub(super) fn html(body: &str) -> Reply {
    Reply::Html(format!(
        "<html><head><title>t</title></head><body>{body}</body></html>"
    ))
}

pub(super) fn url(s: &str) -> Url {
    Url::parse(s).unwrap()
}

pub(super) fn localhost() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

pub(super) const NOT_FOUND: &[u8] =
    b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";

/// Reads one request head and returns its path.
pub(super) fn read_request(stream: &std::net::TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
        line.clear();
    }
    Some(request_line.split(' ').nth(1).unwrap_or("/").to_owned())
}

/// Plain-thread server: robots.txt is 404; any other request gets its headers at once and
/// then a body of `bytes` bytes, one per second.
pub(super) fn spawn_dripping_site(bytes: usize) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let Some(path) = read_request(&stream) else {
                    return;
                };
                if path == "/robots.txt" {
                    let _ = stream.write_all(NOT_FOUND);
                    return;
                }
                let head = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {bytes}\r\nconnection: close\r\n\r\n"
                );
                if stream.write_all(head.as_bytes()).is_err() {
                    return;
                }
                for _ in 0..bytes {
                    if stream.write_all(b"a").is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
        }
    });
    addr
}

/// The crawler's own router on 127.0.0.1:0.
pub(super) async fn spawn_crawler_server(crawler: &Arc<Crawler>) -> String {
    format!(
        "http://{}",
        serve(crate::routes::router(Arc::clone(crawler))).await
    )
}

/// Events of the current thread up to the level `.1`, each as ` target=…` and its ` name=value`
/// fields; span fields too, since a log line prints them with its event.
#[derive(Clone)]
pub(super) struct Captured(Arc<Mutex<Vec<String>>>, tracing::Level);

impl Captured {
    pub(super) fn up_to(level: tracing::Level) -> Self {
        static KEEP_CALLSITES_ON: std::sync::Once = std::sync::Once::new();
        // Parallel tests hit callsites with no subscriber and tracing caches that as "never"
        // for every thread; a global subscriber that never says never keeps them on, so the
        // thread's own capture decides per event.
        KEEP_CALLSITES_ON.call_once(|| {
            let _ = tracing::subscriber::set_global_default(Passive);
        });
        Self(Arc::default(), level)
    }

    pub(super) fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// Records nothing; enabled, so no callsite is cached as disabled.
struct Passive;

impl tracing::Subscriber for Passive {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

impl tracing::Subscriber for Captured {
    /// The default answers "never" above the cut, which tracing caches per callsite; `enabled`
    /// decides per event instead.
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= self.1
    }
    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let mut fields = Fields(format!(" target={}", span.metadata().target()));
        span.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(format!(" target={}", event.metadata().target()));
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[derive(Default)]
struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.push_str(&format!(" {}={value}", field.name()));
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

/// `http://{host}:{port}` for a public test host served on loopback at `addr`.
pub(super) fn public_base(host: &str, addr: SocketAddr) -> String {
    test_seam::add_public_host(host, localhost());
    format!("http://{host}:{}", addr.port())
}

pub(super) fn domains(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|id| id.to_string()).collect()
}
