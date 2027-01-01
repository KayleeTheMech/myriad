//! Helpers shared by the unit tests: an index served on 127.0.0.1:0 with a client for it, an
//! engine stand-in, and the filter releases it serves.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use tempfile::TempDir;

use common::bloom::{self, Bloom};
use common::releases::{LABEL_FP_ONE_IN, LABEL_TIER_MAX_BYTES};
use common::subscription::{self, EngineFilters, LocalFilter};
use common::{
    FilterSet, IngestDocument, Language, LocalOverride, ReleaseManifest, Role, SearchResponse,
    SubscribedRelease, Tier,
};

use common::snippet::DEFAULT_MAX_CHARS as DEFAULT_SNIPPET_MAX_CHARS;

use crate::engine_filters;
use crate::own_filters::OwnFilters;
use crate::ranking::Ranking;
use crate::routes::router;
use crate::search::Searches;
use crate::slop::SlopCounts;
use crate::store::Store;

/// A running index, with the client and data directory its tests use.
pub(crate) struct Node {
    pub(crate) base: String,
    pub(crate) http: reqwest::Client,
    dir: TempDir,
    stop: Arc<AtomicBool>,
    served: tokio::task::JoinHandle<()>,
}

/// An index that commits every page, so a page is searchable once its ingest returns.
pub(crate) async fn spawn() -> Node {
    spawn_stores(1).await.0
}

/// An index on 127.0.0.1:0 whose stores commit at `commit_pages` pending pages and run no
/// commit timer, with its public and private store and its ranking.
pub(crate) async fn spawn_stores(
    commit_pages: usize,
) -> (Node, Arc<Store>, Arc<Store>, Arc<Ranking>) {
    spawn_in(TempDir::new().unwrap(), commit_pages).await
}

/// An index as `spawn_stores` starts it, over the data directory `dir`.
pub(crate) async fn spawn_in(
    dir: TempDir,
    commit_pages: usize,
) -> (Node, Arc<Store>, Arc<Store>, Arc<Ranking>) {
    let (node, public, private, ranking, _) = spawn_owning(dir, commit_pages).await;
    (node, public, private, ranking)
}

/// [`spawn_in`], with the own filters' entries its `PUT /own-filters` takes.
pub(crate) async fn spawn_owning(
    dir: TempDir,
    commit_pages: usize,
) -> (Node, Arc<Store>, Arc<Store>, Arc<Ranking>, Arc<OwnFilters>) {
    let open = |name: &str| {
        let dir = dir.path().join(name);
        Arc::new(Store::open(&dir, DEFAULT_SNIPPET_MAX_CHARS, commit_pages).unwrap())
    };
    let (public, private) = (open("public"), open("private"));
    let ranking = Arc::new(Ranking::from_env(|_| None).unwrap());
    let slop = Arc::new(SlopCounts::load(dir.path(), Arc::clone(&ranking)).unwrap());
    let own = own(dir.path());
    let app = router(
        Arc::clone(&public),
        Arc::clone(&private),
        Arc::clone(&ranking),
        slop,
        Arc::clone(&own),
        false,
        open_searches(),
    );
    (serve(app, dir).await, public, private, ranking, own)
}

/// The own filters' entries kept in `dir`.
pub(crate) fn own(dir: &std::path::Path) -> Arc<OwnFilters> {
    Arc::new(OwnFilters::load(dir).unwrap())
}

/// Permits enough for any test's searches.
fn open_searches() -> Arc<Searches> {
    Arc::new(Searches::new(64, 0))
}

/// An index that commits every page, whose searches run only while `searches` has slots.
pub(crate) async fn spawn_limited(searches: Arc<Searches>) -> Node {
    let dir = TempDir::new().unwrap();
    let open = |name: &str| {
        Arc::new(Store::open(&dir.path().join(name), DEFAULT_SNIPPET_MAX_CHARS, 1).unwrap())
    };
    let (public, private) = (open("public"), open("private"));
    let ranking = Arc::new(Ranking::from_env(|_| None).unwrap());
    let slop = Arc::new(SlopCounts::load(dir.path(), Arc::clone(&ranking)).unwrap());
    let own = own(dir.path());
    serve(
        router(public, private, ranking, slop, own, true, searches),
        dir,
    )
    .await
}

/// An index that commits every page, with "did you mean" on.
pub(crate) async fn spawn_suggesting() -> Node {
    let dir = TempDir::new().unwrap();
    let open = |name: &str| {
        Arc::new(Store::open(&dir.path().join(name), DEFAULT_SNIPPET_MAX_CHARS, 1).unwrap())
    };
    let (public, private) = (open("public"), open("private"));
    let ranking = Arc::new(Ranking::from_env(|_| None).unwrap());
    let slop = Arc::new(SlopCounts::load(dir.path(), Arc::clone(&ranking)).unwrap());
    serve(
        router(
            public,
            private,
            ranking,
            slop,
            own(dir.path()),
            true,
            open_searches(),
        ),
        dir,
    )
    .await
}

/// An index whose public store follows the filters of the engine at `engine_url`, and commits
/// every page.
pub(crate) async fn spawn_following(engine_url: &str) -> Node {
    let dir = TempDir::new().unwrap();
    let open =
        |name: &str| Store::open(&dir.path().join(name), DEFAULT_SNIPPET_MAX_CHARS, 1).unwrap();
    let (public, private) = (open("public"), open("private"));
    let ranking = Arc::new(Ranking::from_env(|_| None).unwrap());
    let public = Arc::new(public);
    let own = own(dir.path());
    tokio::spawn(engine_filters::follow_engine(
        Arc::clone(&ranking),
        Arc::clone(&public),
        Arc::clone(&own),
        reqwest::Client::new(),
        every_50_ms(engine_url),
    ));
    let slop = Arc::new(SlopCounts::load(dir.path(), Arc::clone(&ranking)).unwrap());
    let app = router(
        public,
        Arc::new(private),
        ranking,
        slop,
        own,
        false,
        open_searches(),
    );
    serve(app, dir).await
}

/// Serves `app` on 127.0.0.1:0 until `Node::stop`.
async fn serve(app: Router, dir: TempDir) -> Node {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = Arc::clone(&stop);
    let served = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                while !stopping.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap()
    });
    Node {
        base: format!("http://{addr}"),
        http: reqwest::Client::new(),
        dir,
        stop,
        served,
    }
}

impl Node {
    /// Stops the server and gives back its data directory; the stores close once the
    /// caller drops its handles too, as at the end of a process.
    pub(crate) async fn stop(self) -> TempDir {
        drop(self.http);
        self.stop.store(true, Ordering::Relaxed);
        self.served.await.unwrap();
        self.dir
    }

    /// `POST {path}` with `document`; the status.
    pub(crate) async fn ingest(&self, path: &str, document: &IngestDocument) -> StatusCode {
        self.http
            .post(format!("{}{path}", self.base))
            .json(document)
            .send()
            .await
            .unwrap()
            .status()
    }

    /// `GET {path}?q={query}`, which must answer 200.
    pub(crate) async fn search(&self, path: &str, query: &str) -> SearchResponse {
        let url = reqwest::Url::parse_with_params(&format!("{}{path}", self.base), [("q", query)])
            .unwrap();
        let response = self.http.get(url).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response.json().await.unwrap()
    }

    /// The snippet of the one public result for `query`.
    pub(crate) async fn snippet(&self, query: &str) -> String {
        let response = self.search("/search", query).await;
        assert_eq!(response.results.len(), 1, "{response:?}");
        response.results[0].snippet.clone()
    }
}

/// The sorted URLs of the public results for `query`.
pub(crate) async fn urls(node: &Node, query: &str) -> Vec<String> {
    let response = node.search("/search", query).await;
    let mut urls: Vec<String> = response.results.into_iter().map(|r| r.url).collect();
    urls.sort();
    urls
}

/// A page with the title "Title", crawled at a fixed time.
pub(crate) fn page(url: &str, text: &str) -> IngestDocument {
    IngestDocument {
        url: url.to_owned(),
        title: "Title".to_owned(),
        text: text.to_owned(),
        snippet_text: text.to_owned(),
        description: None,
        language: Some(Language::En),
        max_snippet_chars: None,
        crawled_at: 1_761_350_400,
        etag: None,
        last_modified: None,
        links: Vec::new(),
    }
}

/// Settings that poll the engine at `engine` every 50 ms.
pub(crate) fn every_50_ms(engine: &str) -> EngineFilters {
    EngineFilters {
        url: engine.to_owned(),
        every: Duration::from_millis(50),
        wait: Duration::ZERO,
        label_cap: LABEL_TIER_MAX_BYTES,
    }
}

/// Waits up to 5 s for `done`.
pub(crate) async fn until(mut done: impl AsyncFnMut() -> bool) {
    for _ in 0..100 {
        if done().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(done().await, "never reached the expected state");
}

/// A label-tier release of `ids`, built as the filters service builds it.
pub(crate) fn release(filter: &str, version: u64, ids: &[&str]) -> Bloom {
    let manifest = ReleaseManifest {
        filter: filter.into(),
        tier: Tier::Label,
        version,
        expires_at: u64::MAX,
        n: 100,
        fp_one_in: LABEL_FP_ONE_IN,
        // One seed per version, as a new release has its own, and not random, so that a test filter never holds
        // by chance what it was not given.
        seed: format!("{version:0>42}A"),
        bloom_sha256: String::new(),
        levels: Vec::new(),
    };
    bloom::build(manifest, ids, LABEL_TIER_MAX_BYTES).unwrap()
}

type Served = Arc<(FilterSet, HashMap<String, Bloom>)>;

/// An engine stand-in on 127.0.0.1:0 serving `GET /filters` and the files, each release with its
/// default role; returns its URL.
pub(crate) async fn spawn_engine(
    releases: Vec<(Option<Role>, Bloom)>,
    overrides: Vec<LocalOverride>,
) -> String {
    let named = releases
        .into_iter()
        .map(|(default_role, filter)| (default_role, filter, None))
        .collect();
    spawn_engine_named(named, overrides).await
}

/// [`spawn_engine`] with the local name the engine knows each filter by, if not its own.
pub(crate) async fn spawn_engine_named(
    releases: Vec<(Option<Role>, Bloom, Option<&str>)>,
    overrides: Vec<LocalOverride>,
) -> String {
    let releases = releases
        .into_iter()
        .map(|(default_role, filter, local_name)| {
            let release = SubscribedRelease {
                default_role,
                manifest: filter.manifest().clone(),
                local_name: local_name.map(str::to_owned),
                holder_key: None,
                in_index: false,
            };
            (release, filter)
        })
        .collect();
    spawn_engine_with(releases, overrides).await
}

/// [`spawn_engine`] serving `releases` as given, `holder_key` and `in_index` included.
pub(crate) async fn spawn_engine_with(
    releases: Vec<(SubscribedRelease, Bloom)>,
    overrides: Vec<LocalOverride>,
) -> String {
    let mut subscribed = Vec::new();
    let mut files = HashMap::new();
    for (release, bloom) in releases {
        // The engine serves the files under the name it knows the filter by.
        files.insert(release.name().to_owned(), bloom);
        subscribed.push(release);
    }
    let set = FilterSet {
        releases: subscribed,
        overrides,
        events: vec![],
    };
    let served: Served = Arc::new((set, files));
    let file = |State(served): State<Served>, Path((name, kind)): Path<(String, String)>| async move {
        match (served.1.get(&name), kind.as_str()) {
            (Some(bloom), "bloom") => Ok(bloom.bloom_bytes().to_vec()),
            _ => Err(StatusCode::NOT_FOUND),
        }
    };
    let router = Router::new()
        .route(
            "/filters",
            get(|State(served): State<Served>| async move { Json(served.0.clone()) }),
        )
        .route("/filters/{filter}/{kind}", get(file))
        .with_state(served);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    format!("http://{addr}")
}

/// One engine poll as the index makes it, applied to `ranking`; the filters to hold next.
pub(crate) async fn take(
    ranking: &Ranking,
    engine: &str,
    held: &HashMap<String, LocalFilter>,
) -> Result<HashMap<String, LocalFilter>, String> {
    let http = reqwest::Client::new();
    let cap = LABEL_TIER_MAX_BYTES;
    let polled = subscription::poll_local(&http, engine, &engine_filters::TIERS, held, cap).await?;
    ranking.set_labels(&polled);
    Ok(polled.filters)
}

/// Helpers for tests of a `Store` on its own, without a server.
pub(crate) mod store {
    use tempfile::TempDir;

    use common::{IngestDocument, Language, PageRecord};

    use crate::store::Store;

    /// A store that commits every page, so each test searches what it just ingested.
    pub(crate) fn open() -> (TempDir, Store) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path(), 160, 1).unwrap();
        (dir, store)
    }

    pub(crate) fn page(
        url: &str,
        title: &str,
        text: &str,
        language: Option<Language>,
    ) -> IngestDocument {
        IngestDocument {
            url: url.to_owned(),
            title: title.to_owned(),
            text: text.to_owned(),
            snippet_text: text.to_owned(),
            description: None,
            language,
            max_snippet_chars: None,
            crawled_at: 0,
            etag: None,
            last_modified: None,
            links: Vec::new(),
        }
    }

    pub(crate) fn add(store: &Store, document: &IngestDocument) {
        let id = common::canonical_page_id(&document.url).unwrap();
        store.ingest(&id, document).unwrap();
    }

    pub(crate) fn urls(store: &Store, query: &str) -> Vec<String> {
        found(store, query).0
    }

    /// Result URLs in rank order, and whether the query fell back to OR.
    pub(crate) fn found(store: &Store, query: &str) -> (Vec<String>, bool) {
        let (results, or_fallback) = store.search(query, 20, None).unwrap();
        let urls = results.into_iter().map(|result| result.url).collect();
        (urls, or_fallback)
    }

    /// A page crawled at `at` with the validators given.
    pub(crate) fn fetched(
        url: &str,
        at: u64,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> IngestDocument {
        IngestDocument {
            crawled_at: at,
            etag: etag.map(str::to_owned),
            last_modified: last_modified.map(str::to_owned),
            ..page(url, "T", "word", None)
        }
    }

    /// `(id, crawled_at)` of each record.
    pub(crate) fn listed(records: &[PageRecord]) -> Vec<(&str, u64)> {
        records
            .iter()
            .map(|record| (record.id.as_str(), record.crawled_at))
            .collect()
    }
}
