//! The three compose nodes of D0011 and HTTP helpers shared by the container tests.
#![allow(dead_code)]

pub mod federation;
pub mod hostile;
pub mod taggers;
pub mod users;

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde_json::Value;

use common::{CrawlStatus, SearchResponse};
use testbed::generate::INTRANET_HOST;
use testbed::mock_sites::ManifestEntry;
use testbed::wiki_sample::SampleIndex;

/// Port of every mock host inside compose, so the `Host` header matches the crawled URLs.
pub const MOCK_PORT: u16 = 29900;
pub const CRAWLER_AGENT: &str = "MyriadNode/";
/// The crawls report finished within this time (D0104).
pub const CRAWL_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The index's default `MYRIAD_INDEX_COMMIT_INTERVAL_MS` (compose keeps it) plus a margin: an
/// ingested page is searchable within this time.
pub const INDEX_COMMIT_WAIT: Duration = Duration::from_secs(3);
/// How long [`searchable`] polls before it fails.
const SEARCHABLE_TIMEOUT: Duration = Duration::from_secs(15);

/// One node of compose's table: published ports, the crawler's fixed addresses, its public seed
/// hosts and Wikipedia language.
pub struct Node {
    pub number: u16,
    /// On `testbed`, and for node 1 also on `intranet`.
    pub crawler_ips: &'static [&'static str],
    pub hosts: &'static [&'static str],
    pub wiki_lang: &'static str,
    /// Only node 1 crawls `intranet.test`.
    pub private: bool,
}

pub const NODES: [Node; 3] = [
    Node {
        number: 1,
        crawler_ips: &["10.99.0.201", "10.99.1.201"],
        hosts: &["blog.test", "news-a.test", "mixed-a.test"],
        wiki_lang: "en",
        private: true,
    },
    Node {
        number: 2,
        crawler_ips: &["10.99.0.202"],
        hosts: &["blog.test", "news-b.test", "mixed-b.test"],
        wiki_lang: "de",
        private: false,
    },
    Node {
        number: 3,
        crawler_ips: &["10.99.0.203"],
        hosts: &["blog.test", "slop-a.test", "slop-b.test"],
        wiki_lang: "fr",
        private: false,
    },
];

pub fn node(number: u16) -> &'static Node {
    &NODES[usize::from(number - 1)]
}

pub fn wikipedia_on() -> bool {
    std::env::var("MYRIAD_CRAWL_WIKIPEDIA").is_ok_and(|v| v == "1")
}

/// `MYRIAD_TESTBED_DATA` (default: the repository's `testbed-data/`), the sampler's output that
/// the Wikipedia server serves.
pub fn testbed_data() -> std::path::PathBuf {
    std::env::var_os("MYRIAD_TESTBED_DATA").map_or_else(
        || std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../testbed-data")),
        std::path::PathBuf::from,
    )
}

/// The sampled articles of `lang`, in the order the host lists them.
pub fn sample_index(lang: &str) -> SampleIndex {
    let file = testbed_data()
        .join("wikipedia")
        .join(lang)
        .join("index.json");
    let json = std::fs::read(&file)
        .unwrap_or_else(|err| panic!("{}: {err} (run `make testbed-data`)", file.display()));
    serde_json::from_slice(&json).unwrap_or_else(|err| panic!("{}: {err}", file.display()))
}

impl Node {
    /// The services other than the web step by 10 per node (29171 to 29173, 29181, 29191, ...).
    fn url(&self, port: u16) -> String {
        format!("http://localhost:{}", port + 10 * (self.number - 1))
    }
    /// The webs step by 1 (8080, 8081, 8082).
    pub fn web(&self) -> String {
        format!("http://localhost:{}", 8080 + (self.number - 1))
    }
    pub fn index(&self) -> String {
        self.url(29171)
    }
    pub fn crawler(&self) -> String {
        self.url(29172)
    }
    pub fn engine(&self) -> String {
        self.url(29173)
    }

    /// Hosts of the public crawl, with the node's Wikipedia host under `make wikipedia-test`.
    pub fn public_hosts(&self) -> Vec<Host> {
        let mut hosts: Vec<Host> = self.hosts.iter().map(|name| Host::mock(name)).collect();
        if wikipedia_on() {
            hosts.push(Host::wikipedia(self.wiki_lang));
        }
        hosts
    }

    /// `None` while the crawler is not answering yet.
    pub async fn status(&self) -> Option<CrawlStatus> {
        let response = client()
            .get(format!("{}/status", self.crawler()))
            .send()
            .await
            .ok()?;
        response.error_for_status().ok()?.json().await.ok()
    }

    /// Waits until both crawls report finished and their last pages are committed; fails after
    /// [`CRAWL_TIMEOUT`] from the first call in this test binary, which starts right after the
    /// nodes.
    pub async fn finished_status(&self) -> CrawlStatus {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        // The crawler reports finished once its last page is in the index's writer; the commit
        // follows within the interval. Waited for once per node and test binary.
        static COMMITTED: [std::sync::atomic::AtomicBool; 3] =
            [const { std::sync::atomic::AtomicBool::new(false) }; 3];
        let start = *START.get_or_init(Instant::now);
        loop {
            let status = self.status().await;
            if let Some(status) = &status
                && status.public.finished
                && status.private.finished
            {
                let committed = &COMMITTED[usize::from(self.number - 1)];
                if !committed.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    tokio::time::sleep(INDEX_COMMIT_WAIT).await;
                }
                return status.clone();
            }
            assert!(
                start.elapsed() < CRAWL_TIMEOUT,
                "node {}: crawl not finished after {CRAWL_TIMEOUT:?}: {status:?}",
                self.number
            );
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    /// Paths this node's crawler requested from `host`, in order, told apart from the other
    /// crawlers by its address.
    pub async fn crawler_paths(&self, host: &Host) -> Vec<String> {
        host.requests()
            .await
            .into_iter()
            .filter(|r| {
                r["client_ip"]
                    .as_str()
                    .is_some_and(|ip| self.crawler_ips.contains(&ip))
                    && r["user_agent"]
                        .as_str()
                        .is_some_and(|ua| ua.starts_with(CRAWLER_AGENT))
            })
            .map(|r| r["path"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The engine's `/search` with the per-query switches of D0011.
    pub async fn search(&self, query: &str, switches: &[(&str, &str)]) -> SearchResponse {
        let mut url = reqwest::Url::parse(&format!("{}/search", self.engine())).unwrap();
        url.query_pairs_mut().append_pair("q", query);
        for (name, value) in switches {
            url.query_pairs_mut().append_pair(name, value);
        }
        json(client().get(url)).await
    }
}

/// A mock host and the published address of the server behind it.
pub struct Host {
    pub name: String,
    pub base: String,
}

impl Host {
    pub fn mock(name: &str) -> Host {
        Host {
            name: name.to_owned(),
            base: "http://localhost:29900".to_owned(),
        }
    }

    pub fn wikipedia(lang: &str) -> Host {
        Host {
            name: format!("{lang}.wikipedia.test"),
            base: "http://localhost:29901".to_owned(),
        }
    }

    pub fn intranet() -> Host {
        Host {
            name: INTRANET_HOST.to_owned(),
            base: "http://localhost:29902".to_owned(),
        }
    }

    async fn json<T: serde::de::DeserializeOwned>(&self, path: &str) -> T {
        json(
            client()
                .get(format!("{}{path}", self.base))
                .header(reqwest::header::HOST, format!("{}:{MOCK_PORT}", self.name)),
        )
        .await
    }

    pub async fn manifest(&self) -> Vec<ManifestEntry> {
        self.json("/manifest.json").await
    }

    /// Every request served to the host, in order.
    pub async fn requests(&self) -> Vec<Value> {
        self.json("/requests.json").await
    }
}

pub fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .unwrap()
}

pub async fn json<T: serde::de::DeserializeOwned>(request: reqwest::RequestBuilder) -> T {
    let response = request.send().await.unwrap();
    let url = response.url().to_string();
    assert!(
        response.status().is_success(),
        "{url}: {}",
        response.status()
    );
    response
        .json()
        .await
        .unwrap_or_else(|err| panic!("{url}: {err}"))
}

/// Waits until `node`'s public index returns `url` among its first 100 results for `query`. One
/// commit takes every pending page, so once the last page ingested is searchable, every page
/// ingested before it is too.
pub async fn searchable(node: &Node, query: &str, url: &str) {
    let start = Instant::now();
    loop {
        let mut request = reqwest::Url::parse(&format!("{}/search", node.index())).unwrap();
        request
            .query_pairs_mut()
            .append_pair("q", query)
            .append_pair("limit", "100");
        let response: SearchResponse = json(client().get(request)).await;
        if response.results.iter().any(|r| r.url == url) {
            return;
        }
        assert!(
            start.elapsed() < SEARCHABLE_TIMEOUT,
            "node {}: {url} not searchable for {query:?} after {SEARCHABLE_TIMEOUT:?}",
            node.number
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// `GET {base}{path}?q={query}`.
pub fn search(base: &str, path: &str, query: &str) -> reqwest::RequestBuilder {
    let mut url = reqwest::Url::parse(&format!("{base}{path}")).unwrap();
    url.query_pairs_mut().append_pair("q", query);
    client().get(url)
}

pub fn path_of(url: &str) -> String {
    reqwest::Url::parse(url).unwrap().path().to_owned()
}

/// Manifest entries of `host` that `node` fetched.
pub async fn fetched_entries(node: &Node, host: &Host) -> Vec<ManifestEntry> {
    let fetched: HashSet<String> = node.crawler_paths(host).await.into_iter().collect();
    host.manifest()
        .await
        .into_iter()
        .filter(|e| fetched.contains(&path_of(&e.url)))
        .collect()
}
