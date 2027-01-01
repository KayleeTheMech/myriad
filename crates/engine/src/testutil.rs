//! Real servers on 127.0.0.1:0 for the engine's tests: engines, index and crawler stand-ins.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path as UrlPath, Query},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{get, post},
};
use ed25519_dalek::SigningKey;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

use common::releases::{LABEL_TIER_MAX_BYTES, fp_one_in};
use common::{
    Certificate, FederationRequest, ReleaseManifest, SearchResponse, SearchResult, Tag,
    TagDirection, Tier, VerifyOutcome, VerifyRequest, bloom, signing,
};

use crate::config::Config;
use crate::routes::{federation_router, user_router};
use crate::state::Engine;
use crate::{keys, peers};

pub const SENTINEL: &str = "sentinel-query-7f3a";

/// `POST /federation/search` to `node`, signed by `key` if given.
pub async fn post_federation(
    node: &Node,
    body: Vec<u8>,
    key: Option<&SigningKey>,
) -> reqwest::Response {
    let mut request = reqwest::Client::new()
        .post(format!("{}/federation/search", node.federation))
        .header("content-type", "application/json")
        .header(signing::PROTOCOL_HEADER, signing::PROTOCOL)
        .body(body.clone());
    if let Some(key) = key {
        for (name, value) in keys::sign(key, &body) {
            request = request.header(name, value);
        }
    }
    request.send().await.unwrap()
}

pub fn request_body(query: &str, sent_at: u64, nonce: &str) -> Vec<u8> {
    serde_json::to_vec(&FederationRequest {
        query: query.into(),
        sent_at,
        nonce: nonce.into(),
        to: None,
        filters: None,
    })
    .unwrap()
}

/// A fresh request body naming `filters` (D0062).
pub fn with_filters(query: &str, filters: common::SearchFilters) -> Vec<u8> {
    serde_json::to_vec(&FederationRequest {
        query: query.into(),
        sent_at: peers::unix_now(),
        nonce: signing::nonce(),
        to: None,
        filters: Some(filters),
    })
    .unwrap()
}

/// A request body with the current time and a new nonce.
pub fn fresh(query: &str) -> Vec<u8> {
    request_body(query, peers::unix_now(), &signing::nonce())
}

pub async fn serve(router: Router) -> String {
    serve_on("127.0.0.1:0", router).await.0
}

/// Serves with connect info, as `common::serve` does.
pub async fn serve_on(addr: &str, router: Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind(addr).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap()
    });
    (format!("http://{addr}"), handle)
}

pub fn result(n: u32) -> SearchResult {
    SearchResult {
        url: format!("https://example.test/{n}"),
        title: format!("Page {n}"),
        snippet: format!("snippet {n}"),
        ..SearchResult::default()
    }
}

pub fn page(host: &str, n: u32) -> SearchResult {
    SearchResult {
        url: format!("http://{host}/{n}"),
        title: format!("{host} page {n}"),
        snippet: format!("{host} snippet {n}"),
        ..SearchResult::default()
    }
}

/// Log output written into memory, for a `tracing_subscriber::fmt` writer.
#[derive(Clone, Default)]
pub struct Capture(pub Arc<Mutex<Vec<u8>>>);

impl Capture {
    /// Installs once, and returns, a global subscriber at TRACE that writes into one buffer
    /// everything logged outside a thread-local subscriber. Call it before `set_default` of a
    /// capturing subscriber: parallel tests hit callsites with no subscriber and tracing caches
    /// that as "never" for every thread, and an always-on global keeps them on, so the thread's
    /// own subscriber decides per event.
    pub fn global() -> Capture {
        static GLOBAL: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
        GLOBAL
            .get_or_init(|| {
                let capture = Capture::default();
                let writer = capture.clone();
                tracing_subscriber::fmt()
                    .with_max_level(tracing::Level::TRACE)
                    .with_ansi(false)
                    .with_writer(move || writer.clone())
                    .try_init()
                    .unwrap();
                capture
            })
            .clone()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

impl std::io::Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn random_key() -> SigningKey {
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).unwrap();
    SigningKey::from_bytes(&secret)
}

/// A login secret as the browser derives it: 32 bytes, unpadded base64url.
pub fn login_secret() -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random_key().to_bytes())
}

/// Registers `user` at `node` with a fresh invite and browser key: the key and its certificate.
pub async fn register_user(node: &Node, user: &str, login: &str) -> (SigningKey, Certificate) {
    let code = crate::issuer::invite(&node.engine.config.data_dir).unwrap();
    let key = random_key();
    let body = serde_json::json!({
        "user": user,
        "login": login,
        "code": code,
        "tagger_key": signing::encode_key(&key.verifying_key()),
    });
    let response = node.post("/users/register", body).await;
    assert_eq!(response.status(), 200, "register {user}");
    let answer: serde_json::Value = response.json().await.unwrap();
    let certificate = serde_json::from_value(answer["certificate"].clone()).unwrap();
    (key, certificate)
}

/// A queued tag's fields as the browser signs them with `key`, without the certificate.
pub fn browser_signed(
    key: &SigningKey,
    id: &str,
    filter: &str,
    direction: TagDirection,
    day: u32,
) -> Tag {
    let mut tag = Tag {
        id: id.into(),
        filter: filter.into(),
        direction,
        day,
        certificate: None,
        signature: None,
    };
    tag.signature = Some(signing::sign(key, &tag.signed_bytes()));
    tag
}

/// An index with fixed public results. Its private route holds one document and, like any
/// other path, is only counted.
pub struct IndexStub {
    pub url: String,
    pub searches: Arc<AtomicUsize>,
    pub other: Arc<AtomicUsize>,
    /// Answered as the response's `or_fallback`.
    pub or_fallback: Arc<AtomicBool>,
    /// Each public search's parameters but `q`, in order.
    pub params: Arc<Mutex<Vec<HashMap<String, String>>>>,
    /// Filter names the stub holds no release of: a search choosing one gets it in `unheld`.
    pub unheld: Arc<Mutex<Vec<String>>>,
}

pub const PRIVATE_URL: &str = "http://intranet.test/secret";

impl IndexStub {
    pub async fn start(results: Vec<SearchResult>) -> IndexStub {
        Self::slow(results, Duration::ZERO).await
    }

    pub async fn slow(results: Vec<SearchResult>, delay: Duration) -> IndexStub {
        let searches = Arc::new(AtomicUsize::new(0));
        let other = Arc::new(AtomicUsize::new(0));
        let or_fallback = Arc::new(AtomicBool::new(false));
        let params: Arc<Mutex<Vec<HashMap<String, String>>>> = Arc::default();
        let unheld: Arc<Mutex<Vec<String>>> = Arc::default();
        let (counted, private_hits, fallback_hits, fell_back) = (
            searches.clone(),
            other.clone(),
            other.clone(),
            or_fallback.clone(),
        );
        let (seen, lacking) = (params.clone(), unheld.clone());
        let router = Router::new()
            .route(
                "/search",
                get(
                    move |Query(mut params): Query<HashMap<String, String>>| async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        let query = params.remove("q").unwrap_or_default();
                        let chosen = ["favor", "disfavor"]
                            .iter()
                            .filter_map(|side| params.get(*side))
                            .flat_map(|names| names.split(','))
                            .map(str::to_owned)
                            .collect::<Vec<_>>();
                        let mut unheld: Vec<String> = (lacking.lock().unwrap().iter())
                            .filter(|name| chosen.contains(name))
                            .cloned()
                            .collect();
                        unheld.sort();
                        seen.lock().unwrap().push(params);
                        tokio::time::sleep(delay).await;
                        Json(SearchResponse {
                            query,
                            results,
                            or_fallback: fell_back.load(Ordering::SeqCst),
                            unheld,
                            ..SearchResponse::default()
                        })
                    },
                ),
            )
            .route(
                "/private/search",
                get(move || async move {
                    private_hits.fetch_add(1, Ordering::SeqCst);
                    Json(SearchResponse {
                        query: String::new(),
                        results: vec![SearchResult {
                            url: PRIVATE_URL.into(),
                            title: "secret".into(),
                            snippet: "secret".into(),
                            ..SearchResult::default()
                        }],
                        ..SearchResponse::default()
                    })
                }),
            )
            .fallback(move || async move {
                fallback_hits.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::NOT_FOUND
            });
        IndexStub {
            url: serve(router).await,
            searches,
            other,
            or_fallback,
            params,
            unheld,
        }
    }

    /// The `favor` and `disfavor` parameters of the last public search; `None` for one absent.
    pub fn last_choice(&self) -> (Option<String>, Option<String>) {
        let params = self.params.lock().unwrap();
        let last = params.last().expect("a search");
        (last.get("favor").cloned(), last.get("disfavor").cloned())
    }
}

/// A filter release's files as a maintainer serves them.
#[derive(Clone, Default)]
pub struct Served {
    pub manifest: Vec<u8>,
    pub bloom: Vec<u8>,
}

/// A fixed Bloom seed (32 bytes of 7): under a random one, a small filter now and then holds an id it was never given.
const SEED: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc";

/// A release of `filter` holding `ids`, signed by `key`, sized for at least ten entries.
pub fn release(
    key: &SigningKey,
    filter: &str,
    tier: Tier,
    version: u64,
    expires_at: u64,
    ids: &[&str],
) -> Served {
    let manifest = ReleaseManifest {
        filter: filter.into(),
        tier,
        version,
        expires_at,
        n: ids.len().max(10) as u64,
        fp_one_in: fp_one_in(tier),
        seed: SEED.to_owned(),
        bloom_sha256: String::new(),
        levels: Vec::new(),
    };
    let built = bloom::build(manifest, ids, LABEL_TIER_MAX_BYTES).unwrap();
    Served {
        manifest: serde_json::to_vec(&signing::sign_manifest(key, built.manifest().clone()))
            .unwrap(),
        bloom: built.bloom_bytes().to_vec(),
    }
}

/// A filters service: `GET /filters/{filter}/{manifest,bloom}` and `POST /tags`, which
/// records the tag and answers `tag_status`.
pub struct FiltersStub {
    pub url: String,
    pub key: SigningKey,
    pub filters: Arc<Mutex<HashMap<String, Served>>>,
    pub tags: Arc<Mutex<Vec<Tag>>>,
    /// The node key that signed each received tag, in the same order.
    pub forwarded_by: Arc<Mutex<Vec<String>>>,
    pub tag_status: Arc<AtomicU16>,
    /// The body of the `POST /tags` answer; empty by default.
    pub tag_body: Arc<Mutex<String>>,
    /// `GET /filters`: 404 while `None`.
    pub index: Arc<Mutex<Option<common::FilterIndex>>>,
    /// Requests for a filter's files, found or not.
    pub fetched: Arc<AtomicUsize>,
}

impl FiltersStub {
    pub async fn start() -> FiltersStub {
        let filters: Arc<Mutex<HashMap<String, Served>>> = Arc::default();
        let tags: Arc<Mutex<Vec<Tag>>> = Arc::default();
        let tag_status = Arc::new(AtomicU16::new(202));
        let tag_body: Arc<Mutex<String>> = Arc::default();
        let answer_body = tag_body.clone();
        let index: Arc<Mutex<Option<common::FilterIndex>>> = Arc::default();
        let forwarded_by: Arc<Mutex<Vec<String>>> = Arc::default();
        let fetched = Arc::new(AtomicUsize::new(0));
        let counted = fetched.clone();
        let (served, received, status) = (filters.clone(), tags.clone(), tag_status.clone());
        let forwarders = forwarded_by.clone();
        let serving = index.clone();
        let router = Router::new()
            .route(
                "/filters",
                get(move || async move {
                    let index = serving.lock().unwrap().clone();
                    index.map(Json).ok_or(StatusCode::NOT_FOUND)
                }),
            )
            .route(
                "/filters/{filter}/{file}",
                get(
                    move |UrlPath((filter, file)): UrlPath<(String, String)>| async move {
                        counted.fetch_add(1, Ordering::SeqCst);
                        let filters = served.lock().unwrap();
                        let Some(release) = filters.get(&filter) else {
                            return Err(StatusCode::NOT_FOUND);
                        };
                        match file.as_str() {
                            "manifest" => Ok(release.manifest.clone()),
                            "bloom" => Ok(release.bloom.clone()),
                            _ => Err(StatusCode::NOT_FOUND),
                        }
                    },
                ),
            )
            .route(
                "/tags",
                // Like the filters service: only a body signed by a node key is a tag.
                post(move |headers: HeaderMap, body: Bytes| async move {
                    let Some(forwarder) = signing::signed_by(&headers, &body) else {
                        return StatusCode::UNAUTHORIZED.into_response();
                    };
                    let Ok(tag) = serde_json::from_slice(&body) else {
                        return StatusCode::BAD_REQUEST.into_response();
                    };
                    received.lock().unwrap().push(tag);
                    forwarders
                        .lock()
                        .unwrap()
                        .push(signing::encode_key(&forwarder));
                    let status = StatusCode::from_u16(status.load(Ordering::SeqCst)).unwrap();
                    (status, answer_body.lock().unwrap().clone()).into_response()
                }),
            );
        FiltersStub {
            url: serve(router).await,
            key: random_key(),
            filters,
            tags,
            forwarded_by,
            tag_status,
            tag_body,
            index,
            fetched,
        }
    }

    /// Serves a signed index naming `filters` by name and tier, without metadata.
    pub fn index(&self, filters: &[(&str, Tier)]) {
        let filters = filters
            .iter()
            .map(|(name, tier)| common::FilterInfo {
                name: (*name).into(),
                tier: *tier,
                tone: None,
                title: None,
                description: None,
                criteria: None,
            })
            .collect();
        let index = common::FilterIndex {
            host_key: String::new(),
            day: common::today(),
            filters,
            signature: String::new(),
        };
        *self.index.lock().unwrap() = Some(signing::sign_filter_index(&self.key, index));
    }

    /// Serves a valid release of `filter` holding `ids`, expiring in an hour.
    pub fn publish(&self, filter: &str, tier: Tier, version: u64, ids: &[&str]) {
        let expires_at = peers::unix_now() + 3600;
        self.serve(
            filter,
            release(&self.key, filter, tier, version, expires_at, ids),
        );
    }

    pub fn serve(&self, filter: &str, served: Served) {
        self.filters.lock().unwrap().insert(filter.into(), served);
    }

    /// A `MYRIAD_SUBSCRIPTIONS` entry for `filter`.
    pub fn entry(&self, filter: &str, usage: &str) -> String {
        format!(
            "{}/filters/{filter} {} {usage}",
            self.url,
            signing::encode_key(&self.key.verifying_key())
        )
    }
}

/// A crawler `/verify` that answers the queued outcomes in order, then `unverifiable`.
pub struct CrawlerStub {
    pub url: String,
    pub outcomes: Arc<Mutex<VecDeque<VerifyOutcome>>>,
    pub requests: Arc<Mutex<Vec<VerifyRequest>>>,
}

impl CrawlerStub {
    pub async fn start() -> CrawlerStub {
        let outcomes = Arc::new(Mutex::new(VecDeque::new()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let (queue, seen) = (outcomes.clone(), requests.clone());
        let router = Router::new().route(
            "/verify",
            post(move |Json(request): Json<VerifyRequest>| async move {
                seen.lock().unwrap().push(request);
                let outcome = queue.lock().unwrap().pop_front();
                Json(outcome.unwrap_or(VerifyOutcome::Unverifiable))
            }),
        );
        CrawlerStub {
            url: serve(router).await,
            outcomes,
            requests,
        }
    }

    pub fn queue(&self, outcome: VerifyOutcome) {
        self.outcomes.lock().unwrap().push_back(outcome);
    }

    pub fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

/// An engine with both listeners.
pub struct Node {
    pub engine: Arc<Engine>,
    pub user: String,
    pub federation: String,
    handles: Vec<JoinHandle<()>>,
    _dir: Option<tempfile::TempDir>,
}

impl Node {
    pub async fn start(vars: &[(&str, &str)]) -> Node {
        let dir = tempfile::tempdir().unwrap();
        let mut node = Self::start_in(dir.path(), vars).await;
        node._dir = Some(dir);
        node
    }

    pub async fn start_in(dir: &Path, vars: &[(&str, &str)]) -> Node {
        Self::start_on("127.0.0.1:0", dir, vars).await
    }

    /// `federation_addr` lets a restarted node keep its URL.
    pub async fn start_on(federation_addr: &str, dir: &Path, vars: &[(&str, &str)]) -> Node {
        let mut vars: HashMap<String, String> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        vars.insert("MYRIAD_DATA_DIR".into(), dir.display().to_string());
        // The stub hosts are on loopback.
        vars.entry("MYRIAD_OUTSIDE_FILTERS_PRIVATE_HOSTS".into())
            .or_insert_with(|| "true".into());
        let config = Config::from_vars(|name| vars.get(name).cloned()).unwrap();
        let engine = Engine::start(config).unwrap();
        let (user, user_handle) = serve_on("127.0.0.1:0", user_router(engine.clone())).await;
        // As `main` serves it: per-address cap and trusted proxies included.
        let listener = TcpListener::bind(federation_addr).await.unwrap();
        let federation = format!("http://{}", listener.local_addr().unwrap());
        let (router, trusted) = (
            federation_router(engine.clone()),
            engine.config.trusted_proxies.clone(),
        );
        let federation_handle = tokio::spawn(async move {
            let cap = crate::federation::CONNECTIONS_PER_ADDRESS;
            common::serve_with_address_cap(router, listener, cap, trusted)
                .await
                .unwrap()
        });
        let writer = tokio::spawn(crate::local::run(engine.clone()));
        Node {
            engine,
            user,
            federation,
            handles: vec![user_handle, federation_handle, writer],
            _dir: None,
        }
    }

    /// This node as a `MYRIAD_PEERS` entry.
    pub fn entry(&self, trust: &str, with_key: bool) -> String {
        if with_key {
            format!("{} {trust} {}", self.federation, self.engine.public_key)
        } else {
            format!("{} {trust}", self.federation)
        }
    }

    /// Stops accepting connections, so another server can take the port.
    pub async fn stop(self) {
        crate::local::flush(&self.engine).await;
        for handle in self.handles {
            handle.abort();
            let _ = handle.await;
        }
    }

    /// One round of subscription polling, as the background task does it.
    pub async fn poll(&self) {
        crate::filters::poll(&self.engine, &reqwest::Client::new()).await;
    }

    /// `POST` of `body` as JSON to the user API.
    pub async fn post(&self, path: &str, body: serde_json::Value) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("{}{path}", self.user))
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    /// `GET` from the user API; asserts success.
    pub async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        let response = reqwest::get(format!("{}{path}", self.user)).await.unwrap();
        assert!(
            response.status().is_success(),
            "{path}: {}",
            response.status()
        );
        response.json().await.unwrap()
    }

    pub async fn search(&self, query_string: &str) -> SearchResponse {
        let response = reqwest::get(format!("{}/search?{query_string}", self.user))
            .await
            .unwrap();
        assert!(response.status().is_success(), "{}", response.status());
        response.json().await.unwrap()
    }
}
